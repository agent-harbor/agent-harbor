/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet summary's content (specs/Fleet-Balance/Fleet-Summary.md): what
 * every presentation of it shows (the tray popup, the WebUI's fleet pulse
 * strip and fleet dialog), as wire shapes and the derived values the
 * presentations draw. The wire shapes are the ones the spec names: the tray
 * activity frame of `GET /api/v1/metrics/tokens`, the balance snapshot of
 * `GET /api/v1/fleet/balance` (specs/Schemas/fleet-balance-snapshot.v1.schema.json),
 * the remedies of `GET /api/v1/fleet/remedies` and the balance history of
 * `GET /api/v1/fleet/balance/history`.
 *
 * Every read is a {@link Feed}: a value, or `unavailable` naming the gap
 * (Fleet-Summary.md § Data sources and gaps) when the server does not serve
 * it. A presentation never fills a gap with a number of its own.
 *
 * Types and pure derivations only.
 */

import { format, t, tn } from '../../l10n';
import type { SeriesPoint } from '../charts/series-geometry.js';

/** The data source gaps of Fleet-Summary.md § Data sources and gaps, by id. */
export type FleetGap =
  /** `GET /api/v1/fleet/balance` and its `balance` event (FBAL-M1/M3). */
  | 'balance'
  /** `GET /api/v1/fleet/balance/history` samples and waste events. */
  | 'balance-history'
  /** `?detail=executors` on the history: per-executor CPU samples. */
  | 'executor-history'
  /** `GET /api/v1/account-limits/{id}/history` refused or absent (an older server). */
  | 'account-history'
  /** `GET /api/v1/account-limits` refused or absent. */
  | 'accounts'
  /** `GET /api/v1/fleet/remedies` with the one-line summary. */
  | 'remedies'
  /** `GET /api/v1/metrics/tokens/history`: activity before the page opened. */
  | 'activity-history'
  /** `GET /api/v1/metrics/tokens` itself (a server without tray metrics: 501). */
  | 'activity'
  /** `GET /api/v1/fleet/executors/cpu`: each executor's latest CPU sample (G4). */
  | 'executor-cpu'
  /** `GET /api/v1/fleet/executors/cpu/history`: the fleet's CPU over time (G4). */
  | 'executor-cpu-history'
  /** `GET /api/v1/inbox/response-times`: how quickly the operator answers (G6). */
  | 'response-times'
  /** The operator response latency and who answered, over time (G7). */
  | 'operator-history'
  /** The operator's attention store on their own daemon (G8). */
  | 'attention'
  /** `GET /api/v1/operator/policies/codified`: policies codified from interviews (G9). */
  | 'policies'
  /** `GET /api/v1/metrics/tokens/by-model`: tokens and API-rate equivalent per model (G10). */
  | 'by-model'
  /** `GET /api/v1/sessions/breakdown`: working and waiting sessions per project and agent (G11). */
  | 'sessions-breakdown'
  /** `GET /api/v1/inbox/response-times/histogram`: the answer-time distribution (G12). */
  | 'response-histogram'
  /** `GET /api/v1/operator/git-activity`: commits and changed lines per repository and language (G13). */
  | 'git-activity';

/** One read of the summary's data. */
export type Feed<T> =
  | { state: 'loading' }
  | { state: 'ready'; value: T; asOf: number }
  | { state: 'unavailable'; gap: FleetGap }
  | { state: 'error'; message: string };

export const LOADING: Feed<never> = { state: 'loading' };

/** The tray activity frame (`TrayActivity`, specs/Agent-Harbor-GUI.md § Data source). */
export interface ActivityFrame {
  activeAgents: number;
  tokensPerSec: number;
  targetTokensPerSec: number;
  idleSinceMs?: number | null;
  rateHistory?: number[];
  scope?: 'local' | 'fleet';
  degraded?: boolean;
  executors?: Array<{
    deviceName: string;
    activeAgents: number;
    tokensPerSec: number;
    online: boolean;
  }>;
}

/** One sample of the vital signs' series. */
export interface ActivitySample {
  t: number;
  activeAgents: number;
  tokensPerSec: number;
  targetTokensPerSec: number;
  /** Sessions waiting for the operator's input (the inbox's distinct sessions); absent when unknown. */
  waiting?: number;
}

/**
 * How quickly the operator answers sessions that need input
 * (Fleet-Summary.md § Vital signs → Response time), over `window_seconds`.
 */
export interface ResponseTimes {
  window_seconds: number;
  /** Answered requests in the window. */
  count: number;
  /** Median and 90th percentile seconds from entering the inbox to the answer; `null` with no answer. */
  median_seconds: number | null;
  p90_seconds: number | null;
}

/**
 * The operator drill-down's series (Fleet-Summary.md § Drill-downs → Operator),
 * read from G7, `GET /api/v1/inbox/response-times/history?from=&to=&step=`:
 * per step the answered requests' `count`, `median_seconds`, `p90_seconds`,
 * `present_median_seconds` and `by_responder`.
 */
export interface OperatorHistory {
  /** Answered requests per step. */
  count: SeriesPoint[];
  /** Median, 90th percentile and present median answer time per step, in seconds. */
  p50: SeriesPoint[];
  p90: SeriesPoint[];
  present_p50: SeriesPoint[];
  /** Who answered, per step: the operator, the fleet manager, automatic answers. */
  by_responder: Array<{ t: number; operator: number; manager: number; auto_answer: number }>;
  /** The response target (s) when the history carries it; else the snapshot's operator block gives it. */
  target_seconds: number | null;
}

/** The input and reading surfaces of G8 (Operator-Capacity.md § S4). */
export interface AttentionSurface {
  surface: string;
  front_end: string;
  active_seconds: number;
  input_characters: { typed: number; dictated: number; pasted: number };
  words_spoken: number;
  input_events: Record<string, number>;
  read_words_estimated: { viewport: number | null; gaze: number | null };
}

/** G8, `GET /api/v1/operator/attention`: per step, the operator's attention by surface. */
export interface OperatorAttention {
  step_seconds: number;
  steps: Array<{ t: number; surfaces: AttentionSurface[] }>;
}

/** G9, `GET /api/v1/operator/policies/codified`: policies codified over the window, by destination. */
export interface PoliciesCodified {
  count: number;
  by_destination: { behavior_file: number; spec: number; knowledge_base: number };
}

/** G10, `GET /api/v1/metrics/tokens/by-model?from=&to=`: each model's tokens over the window and now. */
export interface ModelUsage {
  model: string;
  provider: string;
  /** How its tokens were paid for: a subscription's quota, or API billing. */
  billing: 'subscription' | 'api';
  tokens_per_sec_now: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  /** What the window's tokens would have cost at the provider's API prices (USD); `null` unknown. */
  api_rate_equivalent_usd: number | null;
}

/** G10's whole body: the models, and what the subscriptions cost over the window. */
export interface TokensByModel {
  models: ModelUsage[];
  /**
   * The subscriptions' cost over the window (USD): each subscription's price
   * per billing period, prorated to the window's days (`price × days /
   * period days`), from the recorded cost inputs (Fleet-Economics.md, cost
   * lineage `realUsd`); `null` when no price is recorded.
   */
  subscription_cost_usd: number | null;
}

/** G11, `GET /api/v1/sessions/breakdown?group_by=project,agent`: sessions now, per project and agent. */
export interface SessionsBreakdown {
  groups: Array<{ project: string; agent: string; working: number; waiting: number }>;
}

/** G12, `GET /api/v1/inbox/response-times/histogram?window=`: answer times in the metric's buckets. */
export interface ResponseHistogram {
  window_seconds: number;
  /** Upper bounds in seconds (the `ah_operator_response_seconds` buckets) and the answers at most that long, not cumulative. */
  buckets: Array<{ le: number | null; count: number }>;
}

/** G13, `GET /api/v1/operator/git-activity?from=&to=`: commits and changed lines per repository and language. */
export interface GitActivity {
  repositories: Array<{
    repository: string;
    commits: number;
    by_language: Array<{ language: string; added: number; edited: number; removed: number }>;
  }>;
}

/**
 * The fleet summary's one duration format, the app's compact one
 * (account-limits' `formatCompactDuration`): 45s, 4m, 2h, 1h58m, 55h35m.
 * Hours are not folded into days: a sum of active time is not a calendar
 * span.
 */
export function fmtDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return '–';
  if (seconds < 60) return `${Math.round(seconds)}s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const h = Math.floor(minutes / 60);
  const m = minutes % 60;
  return m > 0 ? `${h}h${String(m).padStart(2, '0')}m` : `${h}h`;
}

/** The three resources of the balance (Balance-Model.md). */
/** The four capacities of the balance (Balance-Model.md; operator since 2026-11-24). */
export type Factor = 'inference' | 'compute' | 'backlog' | 'operator';
export const FACTORS: readonly Factor[] = ['operator', 'inference', 'compute', 'backlog'];

/**
 * How far the fleet is from its end state (Remedies.md § Near the practical
 * limit, amended 2026-11-25 by FBAL-AREQ16): `normal`, `remedies-left` (the
 * operator binds at a full load and high autonomy, but reasonable remedies
 * remain) or `near-practical-limit` (nothing reasonable is left).
 */
export type NearLimitState = 'normal' | 'remedies-left' | 'near-practical-limit';

/** Why the workspace buys no more inference (Inference-Remedies.md § Acquisition open or capped). */
export type AcquisitionCapReason = 'policy' | 'authority' | 'supply' | 'rule';

/** The snapshot's `inference` block: whether more inference can be bought. */
export interface InferenceAcquisition {
  acquisition: 'open' | 'capped';
  /** Set while capped. */
  reason: AcquisitionCapReason | null;
}

/** The operator block of the snapshot (Balance-Model.md § Snapshot additions). */
export interface OperatorBlock {
  /** The state of the near-practical-limit check; absent from a server that does not compute it yet. */
  near_limit?: NearLimitState;
  verdict: string;
  basis: string;
  attention_per_session_minutes: number | null;
  attention_available_minutes_per_hour: number | null;
  present_latency_p50_seconds: number | null;
  target_response_seconds: number | null;
  oldest_wait_seconds: number | null;
  capped: boolean;
}

export interface WaitingOnOperator {
  specs: number;
  plans: number;
  initiatives: number;
  inbox: number;
  issues: number;
}

/** One pool of the balance snapshot (Balance-Model.md § Interfaces). */
export interface BalancePool {
  pool: string;
  label: string;
  compute: number;
  inference: number;
  /**
   * The backlog supply; `null` when the server has no source of ready work
   * (Balance-Model.md § Backlog supply `B`, decided 2026-11-27): not known,
   * never 0.
   */
  backlog: number | null;
  /** The operator supply; `null` (or absent, from an older server) when unknown. */
  operator?: number | null;
  throughput: number;
  /** `balanced`, a resource, two joined by `+` in alphabetical order, or `unknown`. */
  state: string;
  deficit_sessions: number | null;
  waiting_on_operator: WaitingOnOperator;
  unknown: { executors: number; accounts: number; operator?: number; backlog?: number };
}

export type PerishableEntry =
  | {
      kind: 'quota_resetting_unused';
      account: string;
      window: string;
      session_hours: number;
      resets_at: string;
    }
  | {
      kind: 'rented_compute_idling';
      executor: string;
      ownership: 'managed' | 'cloud';
      /** Hours run with no session so far: elapsed idle time only. */
      idle_hours: number;
      /** `idle_hours` plus the hours left until the auto-stop; `null` without one. */
      projected_idle_hours: number | null;
      auto_stop_at: string | null;
    };

export type MachineStatus = 'room' | 'ok' | 'full' | 'unknown' | 'offline';

/**
 * The compute and inference that went unused while the operator was away,
 * per night (an away window) over the evidence's span, in session-hours,
 * capped by the observed peak: only the resources whose unused share raised the
 * evidence, the other `null` (Away-Hours.md § Going to waste).
 */
export interface AwayWaste {
  away_nights: number;
  compute: number | null;
  inference: number | null;
}

/** The balance snapshot (`fleet-balance-snapshot.v1`). */
export interface BalanceSnapshot {
  at: string;
  horizon_hours: number;
  sample_interval_seconds: number;
  pools: BalancePool[];
  total: {
    compute: number;
    inference: number;
    backlog: number | null;
    operator?: number | null;
    throughput: number;
    waiting_on_operator: WaitingOnOperator;
    unknown: { executors: number; accounts: number; operator?: number; backlog?: number };
  };
  perishable: PerishableEntry[];
  /** The operator capacity's block (absent from a server before 2026-11-24). */
  operator?: OperatorBlock;
  /** Whether more inference can be bought (absent from a server before 2026-11-25: read as open). */
  inference?: InferenceAcquisition;
  /**
   * What the away hours waste (Away-Hours.md § Going to waste, proposed
   * 2026-11-26): present while the evidence `away-capacity-unused` holds.
   */
  away_waste?: AwayWaste;
  fleet: {
    machines: {
      room: number;
      ok: number;
      full: number;
      unknown: number;
      offline: number;
      executors: Array<{ name: string; status: MachineStatus }> | null;
    };
    accounts: {
      in_rotation: number;
      exhausted: number;
      soonest_reset_at: string | null;
      needs_login: number;
    };
    /** `ready` is `null` when the server has no source of ready work (decided 2026-11-27). */
    work: { running: number; ready: number | null; waiting_on_operator: number };
  };
}

/**
 * An offered remedy as the summary lists it (Remedies.md § The remedy record,
 * plus the `summary` line and `href` Fleet-Summary.md § Remedies adds).
 */
export interface RemedySummary {
  id: string;
  kind: Factor | 'release';
  action: string;
  pool: string;
  /** One line, e.g. "Review 2 plans waiting on you" (the server renders it). */
  summary: string;
  /** Whether the action runs from the summary (no money, no decision). */
  runs_inline: boolean;
  /**
   * Where the remedy's page is (the WebUI path); `null` while the server has
   * no page for it (FBAL-M4: the remedy page is not specified yet), which
   * renders no link.
   */
  href: string | null;
}

/** One balance history sample (Balance-Model.md § Balance history). */
export interface BalanceSample {
  t: number;
  compute: number;
  inference: number;
  backlog: number;
  /** The operator supply; absent from a history without it. */
  operator?: number;
  throughput: number;
  state: string;
  /** Running work (Fleet-Summary.md adds it to the sample). */
  running: number;
  ready: number;
  waiting_on_operator: number;
  /**
   * Σ `spare_sessions` over the online executors, from their measured CPU
   * and memory (Balance-Model.md § Compute supply): the compute no session
   * uses (Fleet-Summary.md G3, amended 2026-11-26).
   */
  spare_compute: number;
}

/** Per-executor CPU samples (`?detail=executors`, Fleet-Summary.md § Compute). */
export interface ExecutorCpuSeries {
  executor: string;
  ownership: 'owned' | 'managed' | 'cloud';
  cores: number;
  /** Busy cores / cores, 0..1 per sample; `null` while offline. */
  points: SeriesPoint[];
  /**
   * The load per sample (Fleet CPU profile: the busy share plus the
   * pressure, so an overloaded machine reads above 1), `null` while offline;
   * the busy share alone where a sample carries no pressure.
   */
  load: SeriesPoint[];
  /** Sessions running per sample. */
  sessions: SeriesPoint[];
}

/**
 * One account's binding window over the range (Fleet-Summary.md § Inference),
 * from `GET /api/v1/account-limits/{account_id}/history`.
 */
export interface AccountUsageSeries {
  /** The account's display name (synthetic in fixtures). */
  account: string;
  /** The window drawn (`rolling_5h`, `weekly`, …). */
  windowKind: string;
  /** Used percent per stored reading. */
  points: SeriesPoint[];
  /** The intervals the window was at its limit. */
  limited: Array<{ from: number; to: number }>;
}

export interface WasteEvent {
  kind: 'quota_expired' | 'executor_idle' | 'backlog_starved';
  at: number;
  /** Session-hours (quota) or hours (executor, backlog). */
  amount: number;
  subject?: string;
}

/** The time ranges of the drill-downs. */
/** The drill-downs' ranges, and 30 d for the operator's activity. */
export type SummaryRange = '1h' | '24h' | '7d' | '30d';
export const RANGE_MS: Record<SummaryRange, number> = {
  '1h': 60 * 60 * 1000,
  '24h': 24 * 60 * 60 * 1000,
  '7d': 7 * 24 * 60 * 60 * 1000,
  '30d': 30 * 24 * 60 * 60 * 1000,
};

export interface BalanceHistory {
  from: number;
  to: number;
  step_seconds: number;
  pool: string;
  samples: BalanceSample[];
  waste: WasteEvent[];
}

/** Whether `state` names `factor` as binding (alone or with another). */
export function binds(state: string, factor: Factor): boolean {
  return state.split('+').includes(factor);
}

/** The pool `any`, which every headline reads (Balance-Model.md § Snapshot additions). */
export function poolAny(snapshot: BalanceSnapshot): BalancePool | undefined {
  return snapshot.pools.find(p => p.pool === 'any');
}

/**
 * A factor of a pool's state as the headline names it: the capacity's
 * technical name (`backlog`, `compute`); a state the WebUI does not know is
 * shown as the server wrote it.
 */
function headlineFactorName(factor: string): string {
  switch (factor) {
    case 'operator':
      return format(t({ ctx: 'capacity: technical name in the balance headline' })`operator`);
    case 'inference':
      return format(t({ ctx: 'capacity: technical name in the balance headline' })`inference`);
    case 'compute':
      return format(t({ ctx: 'capacity: technical name in the balance headline' })`compute`);
    case 'backlog':
      return format(t({ ctx: 'capacity: technical name in the balance headline' })`backlog`);
    default:
      return factor;
  }
}

/** Capacity names joined as the headline and the verdict join them: "backlog and compute". */
function joinCapacityNames(names: readonly string[]): string {
  if (names.length === 0) return '';
  return names.reduce((joined, name) =>
    format(
      t({
        comment:
          'joined: one or more capacity names already joined ("backlog"); name: the next capacity name',
      })`${joined} and ${name}`,
    ),
  );
}

/** "ready work not known": the Ready work supply when no source reports it. */
function readyWorkNotKnown(): string {
  return format(t`ready work not known`);
}

/** Why a pool's balance is unknown, one phrase each ("3 accounts not checked"). */
function unknownReasons(pool: BalancePool): string[] {
  const parts: string[] = [];
  if (pool.operator === null || (pool.unknown.operator ?? 0) > 0)
    parts.push(format(t`operator not measured`));
  // No source of ready work (decided 2026-11-27): said, not dropped.
  if (pool.backlog === null || (pool.unknown.backlog ?? 0) > 0) parts.push(readyWorkNotKnown());
  if (pool.unknown.accounts > 0) {
    const count = pool.unknown.accounts;
    parts.push(
      format(tn('{$count} account not checked', '{$count} accounts not checked', { count })),
    );
  }
  if (pool.unknown.executors > 0) {
    const count = pool.unknown.executors;
    parts.push(
      format(tn('{$count} machine not reporting', '{$count} machines not reporting', { count })),
    );
  }
  return parts;
}

/**
 * The balance headline (Fleet-Popup.md § Balance, kept by Fleet-Summary.md):
 * "Limited by backlog: 6 of 14 sessions", "Balanced: 9 sessions", "Balance
 * unknown: 3 accounts not checked".
 */
export function balanceHeadline(pool: BalancePool): string {
  if (pool.throughput === 0 && pool.state !== 'unknown') {
    if (pool.state === 'balanced') return format(t`Nothing can run: limited by every capacity`);
    const names = joinCapacityNames(pool.state.split('+').map(headlineFactorName));
    return format(
      t({
        comment: 'names: the limiting capacities ("backlog and compute")',
      })`Nothing can run: limited by ${names}`,
    );
  }
  if (pool.state === 'unknown') {
    const parts = unknownReasons(pool);
    if (parts.length === 0) return format(t`Balance unknown`);
    const reasons = parts.join(', ');
    return format(
      t({
        comment: 'reasons: why, comma-separated ("operator not measured, 3 accounts not checked")',
      })`Balance unknown: ${reasons}`,
    );
  }
  const sessions = fmtSessions(pool.throughput);
  if (pool.state === 'balanced') {
    return format(
      t({
        comment: 'sessions: how many sessions can run (a number, maybe with one decimal)',
      })`Balanced: ${sessions} sessions`,
    );
  }
  const names = joinCapacityNames(pool.state.split('+').map(headlineFactorName));
  const possible = fmtSessions(pool.throughput + (pool.deficit_sessions ?? 0));
  return format(
    t({
      comment:
        'names: the limiting capacities ("backlog and compute"); sessions: how many sessions can run; possible: how many could without the limit (numbers, maybe with one decimal)',
    })`Limited by ${names}: ${sessions} of ${possible} sessions`,
  );
}

/**
 * The capacities in the operator's words (the dialog's rows and the
 * bottleneck sentence; the technical name stays in the drill-down's title).
 * Each entry is a getter, read in the current locale.
 */
export const CAPACITY_NAME: Record<Factor, string> = {
  get operator() {
    return format(t({ ctx: 'capacity name: the operator' })`You`);
  },
  get inference() {
    return format(t({ ctx: 'capacity name' })`Inference`);
  },
  get compute() {
    return format(t({ ctx: 'capacity name' })`Machines`);
  },
  get backlog() {
    return format(t({ ctx: 'capacity name' })`Ready work`);
  },
};
/** A capacity as the bottleneck sentence names it (getters, read in the current locale). */
export const BOTTLENECK_PHRASE: Record<Factor, string> = {
  get operator() {
    return format(t({ ctx: 'capacity in "the current bottleneck is …"' })`your answers`);
  },
  get inference() {
    return format(t({ ctx: 'capacity in "the current bottleneck is …"' })`inference`);
  },
  get compute() {
    return format(t({ ctx: 'capacity in "the current bottleneck is …"' })`machines`);
  },
  get backlog() {
    return format(t({ ctx: 'capacity in "the current bottleneck is …"' })`ready work`);
  },
};

/**
 * The verdict (Fleet-Summary.md § The dialog → The bottleneck; the operator,
 * 2026-11-25: "the claim should be "the current bottleneck is ..."): "The
 * current bottleneck is your answers: 9 sessions can run; 14 could without
 * it." Balanced: "There is no bottleneck: …". Nothing can run, unknown: said
 * so.
 */
export function bottleneckSentence(
  pool: BalancePool,
  options: { inferenceCapped?: boolean } = {},
): string {
  const phrase = (f: string) => BOTTLENECK_PHRASE[f as Factor] ?? f;
  const namesOf = (state: string) => joinCapacityNames(state.split('+').map(phrase));
  if (pool.state === 'unknown') {
    const reasons = unknownReasons(pool).join(', ');
    if (!reasons) return format(t`The current bottleneck is not known.`);
    return format(
      t({
        comment: 'reasons: why, comma-separated ("operator not measured, 3 accounts not checked")',
      })`The current bottleneck is not known: ${reasons}.`,
    );
  }
  if (pool.throughput === 0) {
    if (pool.state === 'balanced') return format(t`Nothing can run: every capacity is at zero.`);
    const names = namesOf(pool.state);
    return format(
      t({
        comment: 'names: the limiting capacities ("your answers and machines")',
      })`The current bottleneck is ${names}: nothing can run.`,
    );
  }
  const sessions = fmtSessions(pool.throughput);
  if (pool.state === 'balanced') {
    return format(
      t({
        comment: 'sessions: how many sessions can run (a number, maybe with one decimal)',
      })`There is no bottleneck: the four capacities are balanced at ${sessions} sessions.`,
    );
  }
  const names = namesOf(pool.state);
  const possible = fmtSessions(pool.throughput + (pool.deficit_sessions ?? 0));
  // Two capacities at once are "them", one is "it".
  const verdict = pool.state.includes('+')
    ? format(
        t({
          comment:
            'names: two limiting capacities ("your answers and machines"); sessions: how many sessions can run; possible: how many could without them',
        })`The current bottleneck is ${names}: ${sessions} sessions can run; ${possible} could without them.`,
      )
    : format(
        t({
          comment:
            'names: the limiting capacity ("your answers"); sessions: how many sessions can run; possible: how many could without it',
        })`The current bottleneck is ${names}: ${sessions} sessions can run; ${possible} could without it.`,
      );
  // While the workspace caps acquisition, the verdict says so after it
  // (the operator, 2026-11-25; Inference-Remedies.md § Acquisition open or capped).
  if (options.inferenceCapped && pool.state.split('+').includes('inference')) {
    const capped = format(t`Inference is at the workspace's limit.`);
    return `${verdict} ${capped}`;
  }
  return verdict;
}

/** A session count as the summary prints it: whole numbers, one decimal under 10. */
export function fmtSessions(n: number): string {
  if (!Number.isFinite(n)) return '–';
  if (Math.abs(n) >= 10 || Number.isInteger(n)) return String(Math.round(n));
  return n.toFixed(1).replace(/\.0$/, '');
}

/**
 * The per-factor loss series of Fleet-Summary.md § Drill-downs, from the
 * balance history: in each sample where `factor` binds, the sessions the
 * other two resources could have run but `factor` did not allow
 * (`min(others) − supply`), else 0. For compute this is the CPU-induced
 * inference loss; for inference, the compute idle for want of usable
 * accounts; for backlog, the capacity starved of ready work.
 */
export function lossSeries(samples: readonly BalanceSample[], factor: Factor): SeriesPoint[] {
  return samples.map(s => {
    const own = s[factor];
    if (own === undefined) return { t: s.t, v: null };
    if (!binds(s.state, factor)) return { t: s.t, v: 0 };
    // A history without the operator compares the three it has.
    const others = FACTORS.filter(f => f !== factor)
      .map(f => s[f])
      .filter((v): v is number => v !== undefined);
    return { t: s.t, v: Math.max(0, Math.min(...others) - own) };
  });
}

/**
 * The Ready work row where its supply is not measured: the ready count, or
 * "ready work not known" when `fleet.work.ready` is `null` (decided
 * 2026-11-27), never "null" or 0.
 */
export function readyWorkProxy(ready: number | null): string {
  if (ready === null) return readyWorkNotKnown();
  const count = ready;
  return format(tn('{$count} ready to start', '{$count} ready to start', { count }));
}

/** A pool's operator supply: `null` when unknown or not reported. */
export function operatorSupply(pool: BalancePool): number | null {
  return typeof pool.operator === 'number' && Number.isFinite(pool.operator) ? pool.operator : null;
}

/** The session-hours under a loss series sampled every `stepSeconds`. */
export function sessionHours(points: readonly SeriesPoint[], stepSeconds: number): number {
  let total = 0;
  for (const p of points) if (p.v !== null) total += p.v * (stepSeconds / 3600);
  return total;
}

/**
 * What each gap needs from the server, in the words the unavailable states
 * show: what is missing, never a route or a gap's id (Fleet-Summary.md §
 * Data sources and gaps holds the full list; `GAP_SOURCE` names the read
 * for a tooltip). Each entry is a getter, read in the current locale.
 */
export const GAP_NEEDS: Record<FleetGap, string> = {
  get activity() {
    return format(t`This server does not stream fleet activity yet.`);
  },
  get 'activity-history'() {
    return format(t`The server does not keep activity from before this page opened yet.`);
  },
  get balance() {
    return format(t`The server does not measure the four capacities yet.`);
  },
  get 'balance-history'() {
    return format(t`The server does not record the capacities over time yet.`);
  },
  get 'executor-history'() {
    return format(t`Machines do not report their CPU over time yet.`);
  },
  get accounts() {
    return format(t`The account limits are not available to this browser.`);
  },
  get 'account-history'() {
    return format(t`The server does not record the account limits over time yet.`);
  },
  get remedies() {
    return format(t`The server does not suggest remedies.`);
  },
  get 'executor-cpu'() {
    return format(t`Machines report their load and free slots, not their CPU use, yet.`);
  },
  get 'executor-cpu-history'() {
    return format(t`The server does not keep CPU from before this page opened yet.`);
  },
  get 'operator-history'() {
    return format(t`The server does not record your answer times and who answered yet.`);
  },
  get attention() {
    return format(t`Your own daemon does not record your active time, input and reading yet.`);
  },
  get 'response-times'() {
    return format(t`The server does not record when requests are answered yet.`);
  },
  get 'by-model'() {
    return format(t`The server does not count tokens per model yet.`);
  },
  get 'sessions-breakdown'() {
    return format(t`The server does not group sessions by project and agent yet.`);
  },
  get 'response-histogram'() {
    return format(t`The server does not keep how long your answers took yet.`);
  },
  get 'git-activity'() {
    return format(t`The git activity collector is not running yet.`);
  },
  get policies() {
    return format(t`The server does not count the policies codified from your interviews yet.`);
  },
};

/**
 * The read each gap stands for (Fleet-Summary.md § Data sources and gaps), for
 * a tooltip: the routes stay as they are; the two with words are getters.
 */
export const GAP_SOURCE: Record<FleetGap, string> = {
  get activity() {
    const route = 'GET /api/v1/metrics/tokens';
    return format(
      t({ comment: 'route: an HTTP request, kept as it is' })`${route}, the activity stream (A1)`,
    );
  },
  'activity-history': 'GET /api/v1/metrics/tokens/history (G1)',
  balance: 'GET /api/v1/fleet/balance (G2)',
  'balance-history': 'GET /api/v1/fleet/balance/history (G3)',
  'executor-history': 'GET /api/v1/fleet/balance/history?detail=executors (G4)',
  accounts: 'GET /api/v1/account-limits (A2)',
  'account-history': 'GET /api/v1/account-limits/{account_id}/history (A3)',
  remedies: 'GET /api/v1/fleet/remedies (G5)',
  'executor-cpu': 'GET /api/v1/fleet/executors/cpu (G4)',
  'executor-cpu-history': 'GET /api/v1/fleet/executors/cpu/history (G4)',
  'operator-history': 'GET /api/v1/inbox/response-times/history (G7)',
  get attention() {
    const route = 'GET /api/v1/operator/attention';
    return format(
      t({ comment: 'route: an HTTP request, kept as it is' })`${route} on your own daemon (G8)`,
    );
  },
  'response-times': 'GET /api/v1/inbox/response-times (G6)',
  'by-model': 'GET /api/v1/metrics/tokens/by-model (G10)',
  'sessions-breakdown': 'GET /api/v1/sessions/breakdown (G11)',
  'response-histogram': 'GET /api/v1/inbox/response-times/histogram (G12)',
  'git-activity': 'GET /api/v1/operator/git-activity (G13)',
  policies: 'GET /api/v1/operator/policies/codified (G9)',
};

function finite(value: unknown, field: string): number {
  if (typeof value !== 'number' || !Number.isFinite(value))
    throw new Error(`${field} must be a finite number`);
  return value;
}

/**
 * Reads one `data:` payload of the activity stream (the tray's
 * `parseTrayActivityPayload`, electron-app/src/main/tray-metrics-feed.ts):
 * the three numbers are required, the rest optional and checked.
 */
export function parseActivityFrame(payload: string): ActivityFrame {
  const raw: unknown = JSON.parse(payload);
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new Error('activity frame must be a JSON object');
  }
  const o = raw as Record<string, unknown>;
  const frame: ActivityFrame = {
    activeAgents: finite(o['activeAgents'], 'activeAgents'),
    tokensPerSec: finite(o['tokensPerSec'], 'tokensPerSec'),
    targetTokensPerSec: finite(o['targetTokensPerSec'], 'targetTokensPerSec'),
  };
  const idle = o['idleSinceMs'];
  if (idle === null || (typeof idle === 'number' && Number.isFinite(idle)))
    frame.idleSinceMs = idle;
  if (o['scope'] === 'fleet' || o['scope'] === 'local') frame.scope = o['scope'];
  if (o['degraded'] === true) frame.degraded = true;
  if (Array.isArray(o['executors'])) {
    frame.executors = o['executors']
      .filter((e): e is Record<string, unknown> => typeof e === 'object' && e !== null)
      .map(e => ({
        deviceName: String(e['deviceName'] ?? ''),
        activeAgents: typeof e['activeAgents'] === 'number' ? e['activeAgents'] : 0,
        tokensPerSec: typeof e['tokensPerSec'] === 'number' ? e['tokensPerSec'] : 0,
        online: e['online'] === true,
      }));
  }
  return frame;
}

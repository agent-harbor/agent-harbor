/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's live services (WTA-AREQ4): each read is the source
 * specs/Fleet-Balance/Fleet-Summary.md § Data sources and gaps names for it,
 * on this origin with the WebUI's session cookie.
 *
 * - Activity: `GET /api/v1/metrics/tokens?scope=fleet` (SSE), read as the
 *   tray reads it, reconnecting after a drop. `501` (no tray metrics on this
 *   server) or `404` is the `activity` gap and is not retried.
 * - Accounts: `GET /api/v1/account-limits` and
 *   `GET /api/v1/account-limits/{id}/history` (served today).
 * - The balance, its history, the executors' CPU history, the remedies and
 *   the activity history are read at the paths the spec gives them. A server
 *   that does not serve one answers `404` (or `501`), which is reported as
 *   that read's gap: the View shows its unavailable state, never a number of
 *   its own.
 */

import type { AccountLimitHistory, AccountLimitsList, InboxItem } from '@agent-harbor/rest-client';
import {
  bindingWindow,
  limitedSpans,
  summarizeAccounts,
  usedSeries,
} from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import {
  RANGE_MS,
  parseActivityFrame,
  type AccountUsageSeries,
  type ActivitySample,
  type BalanceHistory,
  type BalanceSnapshot,
  type ExecutorCpuSeries,
  type OperatorHistory,
  type Feed,
  type FleetGap,
  type RemedySummary,
  type SummaryRange,
  type OperatorAttention,
  type PoliciesCodified,
  type GitActivity,
  type ModelUsage,
  type TokensByModel,
  type ResponseHistogram,
  type SessionsBreakdown,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { ExecutorCpu } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import type { CpuStat } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { useInbox } from '../../contexts/InboxContext';
import { usePlatform } from '../../contexts/PlatformContext';
import { readExecutorSummary, type ExecutorSummaryService } from '../../services/executor-summary';
import type { ActivitySink, FleetPulseServices, WaitingNow } from './fleet-pulse-services';

/** The balance and the remedies are re-read once a minute while on screen. */
export const FLEET_POLL_MS = 60_000;
const RECONNECT_MS = [2_000, 5_000, 15_000, 30_000];
/** At most this many accounts are drawn in the inference drill-down. */
export const MAX_ACCOUNTS_DRAWN = 8;

type Fetch = typeof fetch;

function hasWindow(): boolean {
  return typeof window !== 'undefined' && typeof window.fetch === 'function';
}

/** A status that says the server does not serve the route. */
function notServed(status: number): boolean {
  return status === 404 || status === 405 || status === 501;
}

async function readJson<T>(
  fetchImpl: Fetch,
  path: string,
  gap: FleetGap,
  accept: (body: unknown) => T | null,
): Promise<Feed<T>> {
  if (!hasWindow()) return { state: 'loading' };
  try {
    const response = await fetchImpl(path, { headers: { accept: 'application/json' } });
    if (notServed(response.status) || response.status === 401 || response.status === 403) {
      return { state: 'unavailable', gap };
    }
    if (!response.ok) {
      // Shown under the read's "could not be read" state (FleetDialog's Unavailable).
      const status = response.status;
      return {
        state: 'error',
        message: format(
          t({
            comment: '{$path} is an API path, {$status} an HTTP status code',
          })`GET ${path} failed with ${status}`,
        ),
      };
    }
    const value = accept(await response.json());
    // A body without the specified shape is a server that does not serve it yet.
    return value === null
      ? { state: 'unavailable', gap }
      : { state: 'ready', value, asOf: Date.now() };
  } catch (error) {
    return { state: 'error', message: error instanceof Error ? error.message : String(error) };
  }
}

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);
const ms = (iso: unknown): number =>
  typeof iso === 'string' ? Date.parse(iso) : typeof iso === 'number' ? iso : NaN;

/** Accepts a balance snapshot with the pool `any` (Balance-Model.md § Snapshot additions). */
export function acceptBalance(body: unknown): BalanceSnapshot | null {
  if (!isObject(body) || !Array.isArray(body['pools']) || !isObject(body['fleet'])) return null;
  const snapshot = body as unknown as BalanceSnapshot;
  return snapshot.pools.some(p => p.pool === 'any') ? snapshot : null;
}

/** Accepts the balance history (Fleet-Summary.md § Balance history read). */
export function acceptHistory(body: unknown): BalanceHistory | null {
  if (!isObject(body) || !Array.isArray(body['samples'])) return null;
  const samples = (body['samples'] as unknown[]).filter(isObject).map(s => ({
    t: ms(s['at']),
    compute: Number(s['compute']),
    inference: Number(s['inference']),
    backlog: Number(s['backlog']),
    throughput: Number(s['throughput']),
    state: String(s['state'] ?? 'unknown'),
    running: Number(s['running'] ?? NaN),
    ready: Number(s['ready'] ?? NaN),
    waiting_on_operator: Number(s['waiting_on_operator'] ?? NaN),
    spare_compute: Number(s['spare_compute'] ?? NaN),
  }));
  const waste = Array.isArray(body['waste'])
    ? (body['waste'] as unknown[]).filter(isObject).map(w => ({
        kind: w['kind'] as BalanceHistory['waste'][number]['kind'],
        at: ms(w['at']),
        amount: Number(w['session_hours'] ?? w['hours'] ?? 0),
        ...(typeof w['subject'] === 'string' ? { subject: w['subject'] } : {}),
      }))
    : [];
  return {
    from: ms(body['from']),
    to: ms(body['to']),
    step_seconds: Number(body['step_seconds'] ?? 300),
    pool: String(body['pool'] ?? 'any'),
    samples: samples.filter(s => Number.isFinite(s.t)),
    waste,
  };
}

/** Accepts the `executors` detail of the history (Fleet-Summary.md § Compute). */
export function acceptExecutors(body: unknown): ExecutorCpuSeries[] | null {
  if (!isObject(body) || !Array.isArray(body['executors'])) return null;
  return (body['executors'] as unknown[]).filter(isObject).map(e => {
    const cores = Number(e['cores'] ?? 0);
    const rows = Array.isArray(e['samples']) ? (e['samples'] as unknown[]).filter(isObject) : [];
    return {
      executor: String(e['executor'] ?? ''),
      ownership: (e['ownership'] as ExecutorCpuSeries['ownership']) ?? 'owned',
      cores,
      points: rows.map(r => ({
        t: ms(r['at']),
        v: typeof r['busy_cores'] === 'number' && cores > 0 ? r['busy_cores'] / cores : null,
      })),
      // The load: the busy share plus the pressure the cores could not serve.
      load: rows.map(r => ({
        t: ms(r['at']),
        v:
          typeof r['busy_cores'] === 'number' && cores > 0
            ? r['busy_cores'] / cores + (typeof r['pressure'] === 'number' ? r['pressure'] : 0)
            : null,
      })),
      sessions: rows.map(r => ({
        t: ms(r['at']),
        v: typeof r['sessions'] === 'number' ? r['sessions'] : null,
      })),
    };
  });
}

/** Accepts the offered remedies; one without its summary line is not listed. */
/**
 * The sessions waiting for input: the inbox's distinct sessions, and when the
 * longest-waiting item entered it (Fleet-Summary.md § Vital signs).
 */
export function waitingFromInbox(items: readonly InboxItem[]): WaitingNow {
  const sessions = new Set<string>();
  let oldest: number | null = null;
  for (const item of items) {
    // An item no session raised (a rough note) is no session waiting for input.
    if (!item.session) continue;
    sessions.add(item.session.id);
    const t = Date.parse(item.enteredAt);
    if (Number.isFinite(t) && (oldest === null || t < oldest)) oldest = t;
  }
  return { sessions: sessions.size, oldestEnteredAt: oldest };
}

/**
 * Accepts the response-time history (Fleet-Summary.md G7,
 * `GET /api/v1/inbox/response-times/history`): `{ "steps": [{ "at", "count",
 * "median_seconds", "p90_seconds", "present_median_seconds", "by_responder":
 * { "operator", "manager", "auto_answer" } }] }`, optionally with
 * `target_seconds`.
 */
export function acceptOperatorHistory(body: unknown): OperatorHistory | null {
  const steps =
    isObject(body) && Array.isArray(body['steps']) ? (body['steps'] as unknown[]) : null;
  if (!steps) return null;
  const rows = steps.filter(isObject);
  const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  const series = (key: string) => rows.map(r => ({ t: ms(r['at']), v: num(r[key]) }));
  return {
    count: series('count'),
    p50: series('median_seconds'),
    p90: series('p90_seconds'),
    present_p50: series('present_median_seconds'),
    by_responder: rows.map(r => {
      const by = isObject(r['by_responder']) ? r['by_responder'] : {};
      return {
        t: ms(r['at']),
        operator: num(by['operator']) ?? 0,
        manager: num(by['manager']) ?? 0,
        auto_answer: num(by['auto_answer']) ?? 0,
      };
    }),
    target_seconds: num((body as Record<string, unknown>)['target_seconds']),
  };
}

/** Accepts the response-time statistic (Fleet-Summary.md G6). */
export function acceptResponseTimes(body: unknown) {
  if (!isObject(body) || typeof body['count'] !== 'number') return null;
  const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  return {
    window_seconds: num(body['window_seconds']) ?? 86_400,
    count: body['count'],
    median_seconds: num(body['median_seconds']),
    p90_seconds: num(body['p90_seconds']),
  };
}

/** Accepts the executors' latest CPU samples (Fleet-Summary.md G4). */
export function acceptExecutorCpu(body: unknown): ExecutorCpu[] | null {
  if (!isObject(body) || !Array.isArray(body['executors'])) return null;
  const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  return (body['executors'] as unknown[]).filter(isObject).flatMap(e => {
    const cores = num(e['cores']);
    const util = num(e['cpu_util']);
    // A row without its cores or utilization says nothing about the fleet's CPU.
    if (cores === null || util === null || typeof e['executor'] !== 'string') return [];
    return [
      {
        executor: e['executor'],
        cores,
        cpu_util: util,
        load1: num(e['load1']),
        psi_cpu_some: num(e['psi_cpu_some']),
        steal: num(e['steal']),
        online: e['online'] !== false,
      },
    ];
  });
}

/** Accepts G8's attention steps (Fleet-Summary.md § Data sources, the fixtures' shape). */
export function acceptAttention(body: unknown): OperatorAttention | null {
  if (!isObject(body) || !Array.isArray(body['steps'])) return null;
  const n = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
  const nOrNull = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  return {
    step_seconds: n(body['step_seconds']) || 3600,
    steps: (body['steps'] as unknown[]).filter(isObject).map(step => ({
      t: ms(step['at']),
      surfaces: (Array.isArray(step['surfaces']) ? (step['surfaces'] as unknown[]) : [])
        .filter(isObject)
        .map(x => {
          const chars = isObject(x['input_characters']) ? x['input_characters'] : {};
          const read = isObject(x['read_words_estimated']) ? x['read_words_estimated'] : {};
          const events = isObject(x['input_events']) ? x['input_events'] : {};
          return {
            surface: String(x['surface'] ?? 'other'),
            front_end: String(x['front_end'] ?? ''),
            active_seconds: n(x['active_seconds']),
            input_characters: {
              typed: n(chars['typed']),
              dictated: n(chars['dictated']),
              pasted: n(chars['pasted']),
            },
            words_spoken: n(x['words_spoken']),
            input_events: Object.fromEntries(Object.entries(events).map(([k, v]) => [k, n(v)])),
            read_words_estimated: {
              viewport: nOrNull(read['viewport']),
              gaze: nOrNull(read['gaze']),
            },
          };
        }),
    })),
  };
}

/** Accepts G10: `{"models": [...]}`. */
export function acceptByModel(body: unknown): TokensByModel | null {
  if (!isObject(body) || !Array.isArray(body['models'])) return null;
  const n = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
  const models: ModelUsage[] = (body['models'] as unknown[]).filter(isObject).map(m => ({
    model: String(m['model'] ?? ''),
    provider: String(m['provider'] ?? ''),
    billing: m['billing'] === 'api' ? 'api' : 'subscription',
    tokens_per_sec_now: n(m['tokens_per_sec_now']),
    input_tokens: n(m['input_tokens']),
    output_tokens: n(m['output_tokens']),
    cache_read_tokens: n(m['cache_read_tokens']),
    cache_write_tokens: n(m['cache_write_tokens']),
    api_rate_equivalent_usd:
      typeof m['api_rate_equivalent_usd'] === 'number' ? m['api_rate_equivalent_usd'] : null,
  }));
  const cost = body['subscription_cost_usd'];
  return { models, subscription_cost_usd: typeof cost === 'number' ? cost : null };
}

/** Accepts G11: `{"groups": [{"project", "agent", "working", "waiting"}]}`. */
export function acceptBreakdown(body: unknown): SessionsBreakdown | null {
  if (!isObject(body) || !Array.isArray(body['groups'])) return null;
  return {
    groups: (body['groups'] as unknown[]).filter(isObject).map(g => ({
      project: String(g['project'] ?? ''),
      agent: String(g['agent'] ?? ''),
      working: Number(g['working'] ?? 0),
      waiting: Number(g['waiting'] ?? 0),
    })),
  };
}

/** Accepts G12: `{"window_seconds", "buckets": [{"le", "count"}]}`. */
export function acceptHistogram(body: unknown): ResponseHistogram | null {
  if (!isObject(body) || !Array.isArray(body['buckets'])) return null;
  return {
    window_seconds: Number(body['window_seconds'] ?? 0),
    buckets: (body['buckets'] as unknown[]).filter(isObject).map(b => ({
      le: typeof b['le'] === 'number' ? b['le'] : null,
      count: Number(b['count'] ?? 0),
    })),
  };
}

/** Accepts G13: `{"repositories": [{"repository", "commits", "by_language": [...]}]}`. */
export function acceptGit(body: unknown): GitActivity | null {
  if (!isObject(body) || !Array.isArray(body['repositories'])) return null;
  return {
    repositories: (body['repositories'] as unknown[]).filter(isObject).map(r => ({
      repository: String(r['repository'] ?? ''),
      commits: Number(r['commits'] ?? 0),
      by_language: (Array.isArray(r['by_language']) ? (r['by_language'] as unknown[]) : [])
        .filter(isObject)
        .map(l => ({
          language: String(l['language'] ?? ''),
          added: Number(l['added'] ?? 0),
          edited: Number(l['edited'] ?? 0),
          removed: Number(l['removed'] ?? 0),
        })),
    })),
  };
}

/** Accepts G9's count of codified policies. */
export function acceptPolicies(body: unknown): PoliciesCodified | null {
  if (!isObject(body) || typeof body['count'] !== 'number') return null;
  const by = isObject(body['by_destination']) ? body['by_destination'] : {};
  const n = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
  return {
    count: body['count'],
    by_destination: {
      behavior_file: n(by['behavior_file']),
      spec: n(by['spec']),
      knowledge_base: n(by['knowledge_base']),
    },
  };
}

/** Accepts the fleet's CPU over time (Fleet-Summary.md § Data sources, G4). */
export function acceptCpuHistory(body: unknown): CpuStat[] | null {
  if (!isObject(body) || !Array.isArray(body['steps'])) return null;
  const num = (v: unknown) => (typeof v === 'number' && Number.isFinite(v) ? v : null);
  return (body['steps'] as unknown[]).filter(isObject).flatMap(s => {
    const t = ms(s['at']);
    const online = num(s['online']);
    const total = num(s['total']);
    if (!Number.isFinite(t) || online === null || total === null) return [];
    return [
      {
        t,
        online,
        total,
        mean: num(s['mean']),
        min: num(s['min']),
        max: num(s['max']),
        overloaded: num(s['overloaded']) ?? 0,
      },
    ];
  });
}

export function acceptRemedies(body: unknown): RemedySummary[] | null {
  const items =
    isObject(body) && Array.isArray(body['items'])
      ? body['items']
      : Array.isArray(body)
        ? body
        : null;
  if (!items) return null;
  return (items as unknown[])
    .filter(isObject)
    .filter(r => typeof r['summary'] === 'string' && typeof r['id'] === 'string')
    .map(r => ({
      id: String(r['id']),
      kind: r['kind'] as RemedySummary['kind'],
      action: String(r['action'] ?? ''),
      pool: String(r['pool'] ?? 'any'),
      summary: String(r['summary']),
      runs_inline: r['runs_inline'] === true,
      href: typeof r['href'] === 'string' && r['href'] !== '' ? r['href'] : null,
    }));
}

/** Reads the activity stream into `sink` until the returned function is called. */
export function subscribeActivityStream(fetchImpl: Fetch, sink: ActivitySink): () => void {
  if (!hasWindow()) return () => {};
  let stopped = false;
  let controller: AbortController | null = null;
  let timer: ReturnType<typeof setTimeout> | null = null;
  let attempt = 0;

  const retry = (message: string) => {
    if (stopped) return;
    sink.disconnected(message);
    const delay = RECONNECT_MS[Math.min(attempt, RECONNECT_MS.length - 1)]!;
    attempt++;
    timer = setTimeout(connect, delay);
  };

  const connect = () => {
    if (stopped) return;
    controller = new AbortController();
    const signal = controller.signal;
    void (async () => {
      const response = await fetchImpl('/api/v1/metrics/tokens?scope=fleet', {
        headers: { accept: 'text/event-stream' },
        signal,
      });
      if (notServed(response.status)) {
        sink.unavailable();
        return;
      }
      if (!response.ok || !response.body)
        throw new Error(`activity stream answered ${response.status}`);
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        buffer = (buffer + decoder.decode(value, { stream: true })).replace(/\r\n/g, '\n');
        let idx: number;
        while ((idx = buffer.indexOf('\n\n')) !== -1) {
          const raw = buffer.slice(0, idx);
          buffer = buffer.slice(idx + 2);
          const data = raw
            .split('\n')
            .filter(l => l.startsWith('data:'))
            .map(l => l.slice(5).trimStart())
            .join('\n');
          if (!data) continue;
          try {
            sink.frame(parseActivityFrame(data));
            attempt = 0;
          } catch {
            // A malformed frame is skipped; the next one arrives in 2 s.
          }
        }
      }
      retry('activity stream ended');
    })().catch(error => {
      if (signal.aborted || stopped) return;
      retry(error instanceof Error ? error.message : String(error));
    });
  };

  connect();
  return () => {
    stopped = true;
    if (timer) clearTimeout(timer);
    controller?.abort();
  };
}

/**
 * The fleet pulse's live services. `executors` is the shell's executor-summary
 * service, the one its top bar's executor button reads (default: the live
 * read, services/executor-summary.ts).
 */
export function createLiveFleetPulseServices(
  navigate: (path: string) => void,
  executors: ExecutorSummaryService = team => readExecutorSummary(team),
): FleetPulseServices {
  const fetchImpl: Fetch = (...args) => window.fetch(...args);
  // Read in the route component, where the app's InboxContext is.
  const inbox = useInbox();
  // The active team, as the navbar's executor badge reads it.
  const platform = usePlatform();
  const iso = (t: number) => new Date(t).toISOString();
  const historyPath = (range: SummaryRange, detail?: string) => {
    const to = Date.now();
    const params = new URLSearchParams({
      from: iso(to - RANGE_MS[range]),
      to: iso(to),
      step: range === '1h' ? '60s' : range === '24h' ? '5m' : range === '7d' ? '1h' : '6h',
      pool: 'any',
    });
    if (detail) params.set('detail', detail);
    return `/api/v1/fleet/balance/history?${params}`;
  };

  return {
    subscribeActivity: sink => subscribeActivityStream(fetchImpl, sink),
    activityHistory: (from, to) =>
      readJson<ActivitySample[]>(
        fetchImpl,
        `/api/v1/metrics/tokens/history?${new URLSearchParams({ from: iso(from), to: iso(to), step: '15s', scope: 'fleet' })}`,
        'activity-history',
        body =>
          isObject(body) && Array.isArray(body['samples'])
            ? (body['samples'] as unknown[]).filter(isObject).map(s => ({
                t: ms(s['at']),
                activeAgents: Number(s['activeAgents']),
                tokensPerSec: Number(s['tokensPerSec']),
                targetTokensPerSec: Number(s['targetTokensPerSec']),
              }))
            : null,
      ),
    balance: () => readJson(fetchImpl, '/api/v1/fleet/balance', 'balance', acceptBalance),
    remedies: () =>
      readJson(fetchImpl, '/api/v1/fleet/remedies?status=offered', 'remedies', acceptRemedies),
    balanceHistory: range =>
      readJson(fetchImpl, historyPath(range), 'balance-history', acceptHistory),
    executorHistory: range =>
      readJson(fetchImpl, historyPath(range, 'executors'), 'executor-history', acceptExecutors),
    accounts: () =>
      readJson(fetchImpl, '/api/v1/account-limits', 'accounts', body =>
        isObject(body) && Array.isArray(body['accounts'])
          ? summarizeAccounts((body as unknown as AccountLimitsList).accounts)
          : null,
      ),
    accountHistory: async range => {
      const list = await readJson(fetchImpl, '/api/v1/account-limits', 'account-history', body =>
        isObject(body) && Array.isArray(body['accounts'])
          ? (body as unknown as AccountLimitsList)
          : null,
      );
      if (list.state !== 'ready') return list;
      const to = Date.now();
      const since = to - RANGE_MS[range];
      const drawn = list.value.accounts
        .flatMap(account => {
          const window = bindingWindow(account);
          return window ? [{ account, window }] : [];
        })
        .sort((a, b) => b.window.usedPercent - a.window.usedPercent)
        .slice(0, MAX_ACCOUNTS_DRAWN);
      const reads = await Promise.all(
        drawn.map(({ account, window: w }) =>
          readJson<AccountLimitHistory>(
            fetchImpl,
            `/api/v1/account-limits/${encodeURIComponent(account.account_id)}/history?${new URLSearchParams(
              {
                window_kind: w.kind,
                since_ms: String(since),
                limit: '5000',
              },
            )}`,
            'account-history',
            body =>
              isObject(body) && Array.isArray(body['rows'])
                ? (body as unknown as AccountLimitHistory)
                : null,
          ).then(feed => ({ account, kind: w.kind, feed })),
        ),
      );
      const series: AccountUsageSeries[] = [];
      for (const r of reads) {
        if (r.feed.state !== 'ready') continue;
        series.push({
          account: r.account.name,
          windowKind: r.kind,
          points: usedSeries(r.feed.value.rows),
          limited: limitedSpans(r.feed.value.rows, to),
        });
      }
      if (series.length === 0 && reads.length > 0)
        return { state: 'unavailable', gap: 'account-history' };
      return { state: 'ready', value: series, asOf: to };
    },
    waiting: () => (inbox ? waitingFromInbox(inbox.items()) : null),
    responseTimes: () =>
      readJson(
        fetchImpl,
        '/api/v1/inbox/response-times?window=24h',
        'response-times',
        acceptResponseTimes,
      ),
    // G7 is specified but no server serves it yet: its path is read so the
    // drill-down shows it the day a server adds it; until then the read is the gap.
    operatorHistory: range => {
      const to = Date.now();
      return readJson(
        fetchImpl,
        `/api/v1/inbox/response-times/history?${new URLSearchParams({
          from: iso(to - RANGE_MS[range]),
          to: iso(to),
          step: range === '1h' ? '5m' : range === '24h' || range === '7d' ? '1h' : '6h',
        })}`,
        'operator-history',
        acceptOperatorHistory,
      );
    },
    executorCount: async () => {
      if (!hasWindow()) return { state: 'loading' };
      try {
        const summary = await executors(platform.activeTeam());
        return {
          state: 'ready',
          value: { available: summary.available, total: summary.total },
          asOf: Date.now(),
        };
      } catch (error) {
        return { state: 'error', message: error instanceof Error ? error.message : String(error) };
      }
    },
    executorCpu: () =>
      readJson(fetchImpl, '/api/v1/fleet/executors/cpu', 'executor-cpu', acceptExecutorCpu),
    operatorAttention: (from, to) =>
      readJson(
        fetchImpl,
        `/api/v1/operator/attention?${new URLSearchParams({ from: iso(from), to: iso(to), step: '1h' })}`,
        'attention',
        acceptAttention,
      ),
    acceptRemedy: async remedy => {
      if (!hasWindow()) return { state: 'loading' };
      const path = `/api/v1/fleet/remedies/${encodeURIComponent(remedy.id)}/accept`;
      try {
        const response = await fetchImpl(path, {
          method: 'POST',
          headers: { accept: 'application/json', 'content-type': 'application/json' },
          body: JSON.stringify({ option: 0 }),
        });
        if (notServed(response.status) || response.status === 401 || response.status === 403)
          return { state: 'unavailable', gap: 'remedies' };
        if (!response.ok)
          return { state: 'error', message: `POST ${path} failed with ${response.status}` };
        const body: unknown = await response.json();
        const href: string | null =
          isObject(body) && typeof body['href'] === 'string' ? body['href'] : remedy.href;
        return { state: 'ready', value: { href }, asOf: Date.now() };
      } catch (error) {
        return { state: 'error', message: error instanceof Error ? error.message : String(error) };
      }
    },
    tokensByModel: (from, to) =>
      readJson(
        fetchImpl,
        `/api/v1/metrics/tokens/by-model?${new URLSearchParams({ from: iso(from), to: iso(to) })}`,
        'by-model',
        acceptByModel,
      ),
    sessionsBreakdown: () =>
      readJson(
        fetchImpl,
        '/api/v1/sessions/breakdown?group_by=project,agent',
        'sessions-breakdown',
        acceptBreakdown,
      ),
    responseHistogram: range =>
      readJson(
        fetchImpl,
        `/api/v1/inbox/response-times/histogram?window=${range}`,
        'response-histogram',
        acceptHistogram,
      ),
    gitActivity: (from, to) =>
      readJson(
        fetchImpl,
        `/api/v1/operator/git-activity?${new URLSearchParams({ from: iso(from), to: iso(to) })}`,
        'git-activity',
        acceptGit,
      ),
    policiesCodified: (from, to) =>
      readJson(
        fetchImpl,
        `/api/v1/operator/policies/codified?${new URLSearchParams({ from: iso(from), to: iso(to) })}`,
        'policies',
        acceptPolicies,
      ),
    executorCpuHistory: (from, to) =>
      readJson(
        fetchImpl,
        `/api/v1/fleet/executors/cpu/history?${new URLSearchParams({ from: iso(from), to: iso(to), step: '60s' })}`,
        'executor-cpu-history',
        acceptCpuHistory,
      ),
    navigate,
    pollMs: FLEET_POLL_MS,
  };
}

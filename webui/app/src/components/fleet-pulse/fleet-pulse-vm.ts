/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's ViewModel: the WebUI presentation of the fleet summary
 * (specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation). It keeps the
 * activity stream's frames of the last hour (the strip's sparklines), reads
 * the balance and the remedies while on screen, and drives the fleet dialog:
 * open or closed, the overview or one factor's drill-down, the drill-down's
 * time range and its reads.
 *
 * Create it inside a reactive owner (a component, or the sidebar's
 * ViewModel): the stream subscription and the poll end with it.
 */

import { batch, createMemo, createSignal, onCleanup, type Accessor } from 'solid-js';

import type { SeriesPoint } from '@agent-harbor/webui-shared/lib/charts/series-geometry';
import type { AccountsSummary } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import {
  ActivityBuffer,
  sampleSeries,
} from '@agent-harbor/webui-shared/lib/fleet-summary/activity-buffer';
import {
  burnGrade,
  burnPosition,
  burnTone,
  formatRate,
  type BurnGrade,
  type BurnPosition,
} from '@agent-harbor/webui-shared/lib/fleet-summary/burn-grade';
import { formatExecutorCount } from '@agent-harbor/webui-shared/viewmodel/executor-summary-vm';
import {
  CPU_TARGET,
  fleetCpuSummary,
  type ExecutorCpu,
  type FleetCpuSummary,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import {
  addCpuStats,
  cpuStat,
  fmtLoad,
  type CpuStat,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import {
  LOADING,
  fmtDuration,
  RANGE_MS,
  binds,
  bottleneckSentence,
  poolAny,
  type AccountUsageSeries,
  type ActivityFrame,
  type BalanceHistory,
  type BalancePool,
  type BalanceSnapshot,
  type ActivitySample,
  type ExecutorCpuSeries,
  type Factor,
  type Feed,
  type FleetGap,
  type GitActivity,
  type TokensByModel,
  type OperatorAttention,
  type OperatorHistory,
  type PoliciesCodified,
  type ResponseHistogram,
  type SessionsBreakdown,
  type RemedySummary,
  type ResponseTimes,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import {
  INDICATOR_BUCKET_MS,
  INDICATOR_RANGE_MS,
  bucketActivity,
  bucketCpu,
  joinHistory,
  type IndicatorRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/indicators';

import {
  practicalLimit,
  remediesLeft,
  sumAttention,
  sumResponses,
  type PracticalLimit,
} from '@agent-harbor/webui-shared/lib/fleet-summary/operator-numbers';
import {
  readFleetCpuViewSetting,
  saveFleetCpuViewSetting,
  type FleetCpuView,
} from '@agent-harbor/webui-shared/lib/ui-settings';

import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';

import type { FleetPulseServices } from './fleet-pulse-services';

/** The strip's window: the last hour. */
export const STRIP_WINDOW_MS = 60 * 60 * 1000;

/** The activity stream's state. */
export type ActivityState = 'connecting' | 'live' | 'unavailable' | 'disconnected';

export interface BurnView {
  rate: number;
  target: number;
  grade: BurnGrade;
  position: BurnPosition;
  tone: ReturnType<typeof burnTone>;
  /** Percent of the target, `null` without a target. */
  percent: number | null;
  /** "3.4k" */
  rateText: string;
  /** "88% of 3.9k target", "below target (62%)", "no target set" */
  detail: string;
}

export type DialogView = 'overview' | Factor;

/** The operator activity's spans. */
export type ActivitySpan = '24h' | '7d' | '30d';

/** The strip's three indicators, which the dialog shows in detail. */
export type Indicator = 'sessions' | 'burn' | 'cpu';

/** One indicator's series over the dialog's window, and where they come from. */
export interface IndicatorData<T> {
  samples: T[];
  /** `history`: the server's history fills the window; `since-open`: only this page's samples. */
  coverage: 'history' | 'since-open';
  /** The history read's gap when it is not served. */
  gap: FleetGap | null;
}

export interface FleetPulseVM {
  activityState: Accessor<ActivityState>;
  /** The latest frame, `null` before the first. */
  latest: Accessor<ActivityFrame | null>;
  /** The strip's span: the last hour up to now. */
  span: Accessor<{ from: number; to: number }>;
  /** When the recorded series start (the first frame of this page, or the server's history). */
  coveredFrom: Accessor<number | null>;
  /** When this page's first frame arrived: per-machine series start here (no server history carries them). */
  recordedFrom: Accessor<number | null>;
  sessionsSeries: Accessor<SeriesPoint[]>;
  burnSeries: Accessor<SeriesPoint[]>;
  burn: Accessor<BurnView | null>;
  /** Sessions per machine over the last hour, from fleet frames. */
  machineSeries: Accessor<Array<{ device: string; points: SeriesPoint[] }>>;
  /** Machines online and offline in the latest fleet frame; `null` from a local frame. */
  machines: Accessor<{ online: number; offline: number; names: string[] } | null>;
  balance: Accessor<Feed<BalanceSnapshot>>;
  /** The pool `any` of a ready balance. */
  pool: Accessor<BalancePool | undefined>;
  /** The verdict, "The current bottleneck is …", `null` until the balance is ready. */
  headline: Accessor<string | null>;
  /** The strip's balance word: the binding resource, "Balanced", "Unknown". */
  balanceWord: Accessor<string | null>;
  /** The tray header line (Fleet-Popup.md § Header): "12 working on 5 machines · 3.4k tok/s · 88%". */
  header: Accessor<string>;
  /** The strip's accessible name: every glance value in words. */
  stripLabel: Accessor<string>;
  remedies: Accessor<Feed<RemedySummary[]>>;
  accounts: Accessor<Feed<AccountsSummary>>;
  waitingOnYou: Accessor<number | null>;
  /** Sessions waiting for input over the strip's hour (recorded with the frames). */
  waitingSeries: Accessor<SeriesPoint[]>;
  /** How long the longest-waiting session has waited (s), `null` with none. */
  oldestWaitSeconds: Accessor<number | null>;
  /** How quickly the operator answers (G6). */
  responseTimes: Accessor<Feed<ResponseTimes>>;
  /** The response stat: the duration ("4m"), whether it is the median answer or the oldest wait now, and words. */
  responseStat: Accessor<{ text: string; kind: 'median' | 'oldest'; detail: string } | null>;
  /** Each executor's latest CPU sample (G4). */
  executorCpu: Accessor<Feed<ExecutorCpu[]>>;
  /** Executors available and in all (the executor summary), else from the CPU samples; `null` unknown. */
  executorCounts: Accessor<{ online: number; total: number } | null>;
  /** "4/6 executors", the label above the CPU profile; `null` unknown. */
  executorLabel: Accessor<string | null>;
  /** The fleet's CPU numbers, `null` until the CPU samples are ready. */
  cpu: Accessor<FleetCpuSummary | null>;
  /**
   * The fleet's CPU over the strip's hour: the server's history before the
   * page opened (G4), then one sample per CPU read.
   */
  cpuStats: Accessor<CpuStat[]>;
  /** The latest of `cpuStats`, `null` before the first. */
  cpuNow: Accessor<CpuStat | null>;
  /** A longer stretch without a CPU sample is a gap in the lines (ms). */
  cpuMaxGapMs: number;
  /** The CPU in words, for accessible names. */
  cpuWords: Accessor<string>;

  // The dialog.
  isOpen: Accessor<boolean>;
  /** Opens the dialog on `view`, the indicator `focus` highlighted (the tile that was clicked). */
  open(view?: DialogView, focus?: Indicator | null): void;
  /**
   * The indicator in focus: the one whose details are open, else the tile
   * the dialog was opened from until another node opens (a transient "came
   * from here"), else `null`.
   */
  focus: Accessor<Indicator | null>;
  /** The tile the dialog was opened from, until another node opens; `null` from the overview. */
  cameFrom: Accessor<Indicator | null>;
  /**
   * The node the user opened last (a click or a key on its button), `null`
   * after a deep link: its area takes the focus; any opened area scrolls
   * into view.
   */
  userOpened: Accessor<string | null>;
  /** The indicators' window. */
  indicatorRange: Accessor<IndicatorRange>;
  setIndicatorRange(range: IndicatorRange): void;
  indicatorSpan: Accessor<{ from: number; to: number }>;
  /** The activity over the window, bucketed (sessions, waiting, burn). */
  indicatorActivity: Accessor<IndicatorData<ActivitySample>>;
  /** The fleet CPU over the window, bucketed. */
  indicatorCpu: Accessor<IndicatorData<CpuStat>>;
  /** The CPU indicator's view: over time, or each machine now (`ui.fleet.cpuView`). */
  cpuView: Accessor<FleetCpuView>;
  setCpuView(view: FleetCpuView): void;
  /**
   * The operator's activity span: the last 24 h, 7 days (the default; the
   * operator, 2026-11-25) or 30 days.
   */
  activitySpan: Accessor<ActivitySpan>;
  setActivitySpan(span: ActivitySpan): void;
  /** The activity over the span (the sessions waiting on you). */
  spanActivity: Accessor<Feed<ActivitySample[]>>;
  /** The operator's attention by surface, per hour, over the span (G8). */
  spanAttention: Accessor<Feed<OperatorAttention>>;
  /** The answers per step and who answered, over the span (G7). */
  spanResponses: Accessor<Feed<OperatorHistory>>;
  /** Policies codified since midnight and over the span (G9). */
  policies: Accessor<{ today: Feed<PoliciesCodified>; span: Feed<PoliciesCodified> }>;
  /**
   * How far the fleet is from its end state (Remedies.md § Near the
   * practical limit): `near-practical-limit` when the operator binds, most
   * blocked sessions are resolved without them, they already put in a full
   * load and no reasonable remedy is left; `remedies-left` when only the
   * last fails, with the remedies left; else `normal`. The snapshot's
   * `operator.near_limit` wins when served.
   */
  practicalLimit: Accessor<PracticalLimit>;
  /** Local midnight today (the "today" of the operator's numbers). */
  todayStart: Accessor<number>;
  close(): void;
  /** The open factor drill-down (the `capacity` node's child), else `overview`. */
  view: Accessor<DialogView>;
  /** Opens a factor's drill-down under Capacity (`overview` collapses everything). */
  select(view: DialogView): void;
  /**
   * The open path of the dialog's tree of details (Fleet-Summary.md § The
   * dialog → The tree of details): one open node per level, e.g.
   * `['commits', 'repo:agent-harbor']`.
   */
  path: Accessor<string[]>;
  /** Opens node `id` at `level` (closing what was open below), or closes it if it is open. */
  toggleNode(level: number, id: string): void;
  /** Closes the node open at `level` and everything below it. */
  closeNode(level: number): void;
  collapseAll(): void;
  /** Opens a whole path (a deep link: `agent-harbor://fleet/<path>`). */
  openPath(path: readonly string[]): void;
  /** Tokens per model over the activity span (G10). */
  tokensByModel: Accessor<Feed<TokensByModel>>;
  /** Sessions per project and agent now (G11). */
  sessionsBreakdown: Accessor<Feed<SessionsBreakdown>>;
  /** The answer-time distribution over the activity span (G12). */
  responseHistogram: Accessor<Feed<ResponseHistogram>>;
  /** Git activity over the activity span (G13). */
  gitActivity: Accessor<Feed<GitActivity>>;
  range: Accessor<SummaryRange>;
  setRange(range: SummaryRange): void;
  history: Accessor<Feed<BalanceHistory>>;
  executorHistory: Accessor<Feed<ExecutorCpuSeries[]>>;
  accountHistory: Accessor<Feed<AccountUsageSeries[]>>;
  /** The operator response latency and who answered over the range (G7). */
  operatorHistory: Accessor<Feed<OperatorHistory>>;
  /** The drill-down's span for the range, ending now. */
  rangeSpan: Accessor<{ from: number; to: number }>;
  /** Runs a remedy's action: its page, or the inbox for an inline one. */
  runRemedy(remedy: RemedySummary): void;
  navigate(path: string): void;
  /** Re-reads the balance and the remedies now. */
  refresh(): Promise<void>;
  now(): number;
}

const FACTOR_WORD: Record<string, Msg> = {
  inference: t({ comment: 'A binding resource in the strip: inference quota' })`Inference`,
  compute: t({ comment: 'A binding resource in the strip: machine capacity' })`Compute`,
  backlog: t({ comment: 'A binding resource in the strip: work ready to start' })`Backlog`,
};

/**
 * The tree path of a deep link, `agent-harbor://fleet/<path>` (the tray's
 * links into the dialog): `burn`, `commits/repo:agent-harbor`,
 * `capacity/factor:compute`; each segment URL-encoded.
 */
export function parseFleetPath(link: string): string[] {
  const m = /^(?:agent-harbor:\/\/)?fleet\/?(.*)$/.exec(link.trim());
  if (!m || !m[1]) return [];
  return m[1]
    .split('/')
    .filter(Boolean)
    .map(segment => decodeURIComponent(segment));
}

export function createFleetPulseVM(services: FleetPulseServices): FleetPulseVM {
  const now = services.now ?? (() => Date.now());
  const buffer = new ActivityBuffer();
  const [version, setVersion] = createSignal(0);
  const [clock, setClock] = createSignal(now());
  const [activityState, setActivityState] = createSignal<ActivityState>('connecting');
  const [latest, setLatest] = createSignal<ActivityFrame | null>(null);
  const [historyFrom, setHistoryFrom] = createSignal<number | null>(null);
  const [balance, setBalance] = createSignal<Feed<BalanceSnapshot>>(LOADING);
  const [remedies, setRemedies] = createSignal<Feed<RemedySummary[]>>(LOADING);
  const [accounts, setAccounts] = createSignal<Feed<AccountsSummary>>(LOADING);
  const [responseTimes, setResponseTimes] = createSignal<Feed<ResponseTimes>>(LOADING);
  const [executorCpu, setExecutorCpu] = createSignal<Feed<ExecutorCpu[]>>(LOADING);
  const [cpuStats, setCpuStats] = createSignal<CpuStat[]>([]);
  const [executorCount, setExecutorCount] =
    createSignal<Feed<{ available: number; total: number }>>(LOADING);
  const [isOpen, setOpen] = createSignal(false);
  const [path, setPath] = createSignal<string[]>([]);
  const view = createMemo<DialogView>(() => {
    const p = path();
    return p[0] === 'capacity' && p[1]?.startsWith('factor:')
      ? (p[1].slice('factor:'.length) as Factor)
      : 'overview';
  });
  const [tokensByModel, setTokensByModel] = createSignal<Feed<TokensByModel>>(LOADING);
  const [breakdown, setBreakdown] = createSignal<Feed<SessionsBreakdown>>(LOADING);
  const [histogram, setHistogram] = createSignal<Feed<ResponseHistogram>>(LOADING);
  const [git, setGit] = createSignal<Feed<GitActivity>>(LOADING);
  const [range, setRangeSignal] = createSignal<SummaryRange>('24h');
  const [history, setHistory] = createSignal<Feed<BalanceHistory>>(LOADING);
  const [executorHistory, setExecutorHistory] = createSignal<Feed<ExecutorCpuSeries[]>>(LOADING);
  const [accountHistory, setAccountHistory] = createSignal<Feed<AccountUsageSeries[]>>(LOADING);
  const [operatorHistory, setOperatorHistory] = createSignal<Feed<OperatorHistory>>(LOADING);
  const INDICATORS: readonly string[] = ['sessions', 'burn', 'cpu'];
  // The indicator the dialog opened on (its tile was clicked): highlighted,
  // its details closed so the verdict stays above the fold; an open
  // indicator node counts too.
  const [focusSignal, setFocusSignal] = createSignal<Indicator | null>(null);
  const [userOpened, setUserOpened] = createSignal<string | null>(null);
  const focus = createMemo<Indicator | null>(() =>
    INDICATORS.includes(path()[0] ?? '') ? (path()[0] as Indicator) : focusSignal(),
  );
  const [indicatorRange, setIndicatorRangeSignal] = createSignal<IndicatorRange>('1h');
  const [dayActivity, setDayActivity] = createSignal<Feed<ActivitySample[]>>(LOADING);
  const [dayCpu, setDayCpu] = createSignal<Feed<CpuStat[]>>(LOADING);
  const [cpuView, setCpuViewSignal] = createSignal<FleetCpuView>(readFleetCpuViewSetting());
  const [activitySpan, setActivitySpanSignal] = createSignal<ActivitySpan>('7d');
  const [spanActivity, setSpanActivity] = createSignal<Feed<ActivitySample[]>>(LOADING);
  const [spanAttention, setSpanAttention] = createSignal<Feed<OperatorAttention>>(LOADING);
  const [spanResponses, setSpanResponses] = createSignal<Feed<OperatorHistory>>(LOADING);
  const [policiesToday, setPoliciesToday] = createSignal<Feed<PoliciesCodified>>(LOADING);
  const [policiesSpan, setPoliciesSpan] = createSignal<Feed<PoliciesCodified>>(LOADING);
  /** The operator's reads over the span (G1, G7, G8, G9). */
  const readSpan = () => {
    const to = now();
    const from = to - RANGE_MS[activitySpan()];
    const fail = (e: unknown) => ({ state: 'error' as const, message: String(e) });
    batch(() => {
      setSpanActivity(LOADING);
      setSpanAttention(LOADING);
      setSpanResponses(LOADING);
      setPoliciesSpan(LOADING);
    });
    void services.activityHistory(from, to).catch(fail).then(setSpanActivity);
    void services.operatorAttention(from, to).catch(fail).then(setSpanAttention);
    void services.operatorHistory(activitySpan()).catch(fail).then(setSpanResponses);
    void services.policiesCodified(from, to).catch(fail).then(setPoliciesSpan);
    void services.tokensByModel(from, to).catch(fail).then(setTokensByModel);
    void services.sessionsBreakdown().catch(fail).then(setBreakdown);
    void services.responseHistogram(activitySpan()).catch(fail).then(setHistogram);
    void services.gitActivity(from, to).catch(fail).then(setGit);
  };
  const todayStart = () => {
    const d = new Date(clock());
    d.setHours(0, 0, 0, 0);
    return d.getTime();
  };
  const readDay = () => {
    const to = now();
    const from = to - INDICATOR_RANGE_MS['24h'];
    const fail = (e: unknown) => ({ state: 'error' as const, message: String(e) });
    void services.activityHistory(from, to).catch(fail).then(setDayActivity);
    void services.executorCpuHistory(from, to).catch(fail).then(setDayCpu);
    void services.policiesCodified(todayStart(), to).catch(fail).then(setPoliciesToday);
    readSpan();
  };

  // Updates in real time (Fleet-Summary.md § Updates in real time): every
  // frame is recorded, but the page is redrawn only while it is visible; a
  // hidden tab keeps recording and redraws once when it shows again.
  const hidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';
  let pending: { frame: ActivityFrame; at: number } | null = null;
  const publish = (frame: ActivityFrame, at: number) => {
    pending = null;
    batch(() => {
      setLatest(frame);
      setActivityState('live');
      setClock(at);
      setVersion(v => v + 1);
    });
  };
  if (typeof document !== 'undefined') {
    const onVisibility = () => {
      if (!hidden() && pending) publish(pending.frame, pending.at);
    };
    document.addEventListener('visibilitychange', onVisibility);
    onCleanup(() => document.removeEventListener('visibilitychange', onVisibility));
  }

  const unsubscribe = services.subscribeActivity({
    frame(frame) {
      const at = now();
      buffer.push(frame, at, services.waiting()?.sessions ?? null);
      if (hidden()) pending = { frame, at };
      else publish(frame, at);
    },
    unavailable() {
      setActivityState('unavailable');
    },
    disconnected() {
      // The last frames stay drawn; the state says the line has stopped.
      if (activityState() !== 'unavailable') setActivityState('disconnected');
    },
  });
  onCleanup(unsubscribe);

  // The server's activity history, when it has one, fills the hour before
  // the page opened.
  void services.activityHistory(now() - STRIP_WINDOW_MS, now()).then(feed => {
    if (feed.state !== 'ready') return;
    buffer.merge(feed.value, now());
    const first = feed.value[0]?.t;
    if (first !== undefined) setHistoryFrom(first);
    setVersion(v => v + 1);
  });

  // The server's CPU history, when it has one, fills the hour before the page opened.
  void services
    .executorCpuHistory(now() - STRIP_WINDOW_MS, now())
    .catch(e => ({ state: 'error', message: String(e) }) as const)
    .then(feed => {
      if (feed.state === 'ready')
        setCpuStats(prev => addCpuStats(feed.value, prev, STRIP_WINDOW_MS));
    });
  const cpuNow = createMemo(() => {
    const all = cpuStats();
    return all[all.length - 1] ?? null;
  });

  const samples = createMemo(() => {
    version();
    return buffer.samples();
  });
  const span = createMemo(() => ({ from: clock() - STRIP_WINDOW_MS, to: clock() }));
  const coveredFrom = createMemo(() => {
    version();
    const h = historyFrom();
    const f = buffer.firstFrameAt;
    if (h === null) return f;
    if (f === null) return h;
    return Math.min(h, f);
  });
  const sessionsSeries = createMemo(() => sampleSeries(samples(), 'activeAgents'));
  const burnSeries = createMemo(() => sampleSeries(samples(), 'tokensPerSec'));
  const machineSeries = createMemo(() => {
    version();
    return buffer.perDevice();
  });

  const burn = createMemo<BurnView | null>(() => {
    const f = latest();
    if (!f) return null;
    const grade = burnGrade(f, clock());
    const hasTarget = f.targetTokensPerSec > 0;
    const position = burnPosition(grade, hasTarget);
    const percent = hasTarget ? Math.round((f.tokensPerSec / f.targetTokensPerSec) * 100) : null;
    const target = formatRate(f.targetTokensPerSec);
    const detail =
      position === 'idle'
        ? format(t`idle: no active sessions`)
        : position === 'stalled'
          ? format(t`stalled: sessions active, no tokens`)
          : percent === null
            ? format(t`no target set`)
            : position === 'above'
              ? format(
                  t({
                    comment: '{$percent} is a whole percentage, {$target} a compact rate ("3.9k")',
                  })`above target: ${percent}% of ${target}`,
                )
              : position === 'below'
                ? format(
                    t({
                      comment:
                        '{$percent} is a whole percentage, {$target} a compact rate ("3.9k")',
                    })`below target: ${percent}% of ${target}`,
                  )
                : format(
                    t({
                      comment:
                        '{$percent} is a whole percentage, {$target} a compact rate ("3.9k")',
                    })`on target: ${percent}% of ${target}`,
                  );
    return {
      rate: f.tokensPerSec,
      target: f.targetTokensPerSec,
      grade,
      position,
      tone: burnTone(grade),
      percent,
      rateText: formatRate(f.tokensPerSec),
      detail,
    };
  });

  const machines = createMemo(() => {
    const f = latest();
    if (!f || f.scope !== 'fleet' || !f.executors) return null;
    const online = f.executors.filter(e => e.online).length;
    return {
      online,
      offline: f.executors.length - online,
      names: f.executors.map(e => e.deviceName),
    };
  });

  const pool = createMemo(() => {
    const b = balance();
    return b.state === 'ready' ? poolAny(b.value) : undefined;
  });
  const inferenceCapped = () => {
    const b = balance();
    return b.state === 'ready' && b.value.inference?.acquisition === 'capped';
  };
  const headline = createMemo(() => {
    const p = pool();
    return p ? bottleneckSentence(p, { inferenceCapped: inferenceCapped() }) : null;
  });
  const balanceWord = createMemo(() => {
    const p = pool();
    if (!p) return null;
    if (p.state === 'balanced')
      return format(t({ comment: 'The fleet has no bottleneck' })`Balanced`);
    if (p.state === 'unknown')
      return format(t({ comment: "The fleet's bottleneck is not known" })`Unknown`);
    return p.state
      .split('+')
      .map(r => (FACTOR_WORD[r] ? format(FACTOR_WORD[r]!) : r))
      .join(' + ');
  });

  const waitingSeries = createMemo(() => sampleSeries(samples(), 'waiting'));
  const oldestWaitSeconds = createMemo(() => {
    const w = services.waiting();
    return w && w.oldestEnteredAt !== null
      ? Math.max(0, (clock() - w.oldestEnteredAt) / 1000)
      : null;
  });
  const responseStat = createMemo(() => {
    const times = responseTimes();
    if (times.state === 'ready' && times.value.median_seconds !== null) {
      const text = fmtDuration(times.value.median_seconds);
      const count = times.value.count;
      const hours = Math.round(times.value.window_seconds / 3600);
      return {
        text,
        kind: 'median' as const,
        detail: format(
          tn(
            'you answer in {$text} (median of {$count} in {$hours} h)',
            'you answer in {$text} (median of {$count} in {$hours} h)',
            { count, text, hours },
          ),
        ),
      };
    }
    const oldest = oldestWaitSeconds();
    if (oldest !== null) {
      const text = fmtDuration(oldest);
      return {
        text,
        kind: 'oldest' as const,
        detail: format(
          t({ comment: '{$text} is a short duration ("12m")' })`the longest has waited ${text}`,
        ),
      };
    }
    return null;
  });
  const cpu = createMemo(() => {
    const c = executorCpu();
    return c.state === 'ready' ? fleetCpuSummary(c.value) : null;
  });

  const executorCounts = createMemo(() => {
    const n = executorCount();
    if (n.state === 'ready') return { online: n.value.available, total: n.value.total };
    const c = cpu();
    return c ? { online: c.online, total: c.online + c.offline } : null;
  });
  const executorLabel = createMemo(() => {
    const n = executorCounts();
    return n ? formatExecutorCount(n.online, n.total) : null;
  });

  const header = createMemo(() => {
    const f = latest();
    if (!f)
      return activityState() === 'unavailable'
        ? format(t`Fleet activity unavailable`)
        : format(t`Connecting…`);
    const parts: string[] = [];
    // The machines as the CPU tile counts them (one source): "on 6 machines",
    // "on 5 of 6 machines" while some are offline.
    const n = executorCounts();
    const active = f.activeAgents;
    if (!n) parts.push(format(tn('{$active} working', '{$active} working', { active })));
    else {
      const total = n.total;
      const online = n.online;
      parts.push(
        online === total
          ? format(
              tn(
                '{$active} working on {$total} machine',
                '{$active} working on {$total} machines',
                {
                  total,
                  active,
                },
              ),
            )
          : format(
              tn(
                '{$active} working on {$online} of {$total} machine',
                '{$active} working on {$online} of {$total} machines',
                { total, active, online },
              ),
            ),
      );
    }
    const rate = formatRate(f.tokensPerSec);
    parts.push(format(t({ comment: '{$rate} is a compact rate ("3.4k")' })`${rate} tok/s`));
    const percent = burn()?.percent;
    if (percent != null)
      parts.push(format(t({ comment: '{$percent} is a whole percentage' })`${percent}% of target`));
    const waiting = services.waiting()?.sessions ?? 0;
    if (waiting > 0)
      parts.push(format(tn('{$waiting} waiting on you', '{$waiting} waiting on you', { waiting })));
    if (f.degraded) parts.push(format(t`this machine only (fleet reporting unavailable)`));
    return parts.join(' · ');
  });

  /** The CPU in words: the three loads now, and overload. */
  const cpuWords = createMemo(() => {
    const n = cpuNow();
    if (!n || n.mean === null)
      return executorCpu().state === 'loading'
        ? format(t`fleet CPU loading`)
        : format(t`fleet CPU not reported`);
    const mean = fmtLoad(n.mean);
    const highest = fmtLoad(n.max!);
    const lowest = fmtLoad(n.min!);
    const ideal = fmtLoad(CPU_TARGET);
    const overloaded = n.overloaded;
    return overloaded > 0
      ? format(
          tn(
            'fleet CPU load {$mean} on average, highest {$highest}, lowest {$lowest}, against the ideal {$ideal}, {$overloaded} overloaded',
            'fleet CPU load {$mean} on average, highest {$highest}, lowest {$lowest}, against the ideal {$ideal}, {$overloaded} overloaded',
            { overloaded, mean, highest, lowest, ideal },
          ),
        )
      : format(
          t({
            comment: 'CPU loads as percentages ("62%")',
          })`fleet CPU load ${mean} on average, highest ${highest}, lowest ${lowest}, against the ideal ${ideal}`,
        );
  });

  const stripLabel = createMemo(() => {
    const parts: string[] = [];
    const f = latest();
    const state = activityState();
    if (!f)
      parts.push(
        state === 'unavailable'
          ? format(t`fleet activity unavailable`)
          : format(t`fleet activity loading`),
      );
    else {
      const working = f.activeAgents;
      parts.push(
        format(tn('{$working} working session', '{$working} working sessions', { working })),
      );
      const w = services.waiting();
      if (w) {
        const waiting = w.sessions;
        parts.push(
          format(
            tn('{$waiting} waiting for your input', '{$waiting} waiting for your input', {
              waiting,
            }),
          ),
        );
      }
      const r = responseStat();
      if (r) parts.push(r.detail);
      const b = burn();
      if (b) {
        const rate = b.rateText;
        const detail = b.detail;
        parts.push(
          format(
            t({
              comment:
                '{$rate} is a compact rate ("3.4k"), {$detail} how it compares with the target',
            })`burning ${rate} tokens per second, ${detail}`,
          ),
        );
      }
      if (state === 'disconnected') parts.push(format(t`feed reconnecting`));
    }
    const count = executorLabel();
    if (count) parts.push(count);
    parts.push(cpuWords());
    const summary = parts.join('; ');
    return format(
      t({
        comment:
          "The strip's accessible name; {$summary} lists every glance value, separated by semicolons",
      })`Fleet: ${summary}. Open the fleet overview`,
    );
  });

  const readBalance = async () => {
    const fail = (e: unknown) => ({ state: 'error', message: String(e) }) as const;
    const [b, r, c, times, n] = await Promise.all([
      services.balance().catch(fail),
      services.remedies().catch(fail),
      services.executorCpu().catch(fail),
      services.responseTimes().catch(fail),
      services.executorCount().catch(fail),
    ]);
    setExecutorCount(prev => (n.state === 'error' && prev.state === 'ready' ? prev : n));
    // A failed re-read keeps the last good value (TDP-AREQ12's rule).
    setBalance(prev => (b.state === 'error' && prev.state === 'ready' ? prev : b));
    setRemedies(prev => (r.state === 'error' && prev.state === 'ready' ? prev : r));
    setExecutorCpu(prev => (c.state === 'error' && prev.state === 'ready' ? prev : c));
    if (c.state === 'ready')
      setCpuStats(prev => addCpuStats(prev, [cpuStat(c.value, c.asOf)], STRIP_WINDOW_MS));
    setResponseTimes(prev => (times.state === 'error' && prev.state === 'ready' ? prev : times));
  };
  void readBalance();
  if (services.pollMs > 0) {
    const timer = setInterval(() => {
      // Nothing is re-read for a hidden page.
      if (hidden()) return;
      setClock(now());
      void readBalance();
    }, services.pollMs);
    onCleanup(() => clearInterval(timer));
  }

  const limit = createMemo<PracticalLimit>(() => {
    const p = pool();
    const r = spanResponses();
    const a = spanAttention();
    const span = RANGE_MS[activitySpan()];
    const to = clock() + 1;
    const responses =
      r.state === 'ready' ? sumResponses(r.value, to - span, to) : { answers: 0, forYou: 0 };
    const active = a.state === 'ready' ? sumAttention(a.value, to - span, to).activeSeconds : 0;
    const offered = remedies();
    const computed = practicalLimit({
      operatorBinds: !!p && binds(p.state, 'operator'),
      answers: responses.answers,
      forYou: responses.forYou,
      activeSeconds: active,
      spanMs: span,
      remedies: offered.state === 'ready' ? offered.value : null,
    });
    // The server's state wins once the snapshot carries it (Remedies.md §
    // Near the practical limit); the remedies left are still the offered ones.
    const b = balance();
    const served = b.state === 'ready' ? b.value.operator?.near_limit : undefined;
    if (!served || served === computed.state) return computed;
    const left =
      served === 'remedies-left' && offered.state === 'ready' ? remediesLeft(offered.value) : [];
    return { ...computed, state: served, left };
  });

  const indicatorSpan = createMemo(() => {
    const to = clock();
    return { from: to - INDICATOR_RANGE_MS[indicatorRange()], to };
  });
  const gapOf = (f: Feed<unknown>): FleetGap | null => (f.state === 'unavailable' ? f.gap : null);
  const indicatorActivity = createMemo<IndicatorData<ActivitySample>>(() => {
    const live = samples();
    if (indicatorRange() === '1h')
      return {
        samples: live,
        coverage: historyFrom() !== null ? 'history' : 'since-open',
        gap: historyFrom() !== null ? null : 'activity-history',
      };
    const day = dayActivity();
    const joined = day.state === 'ready' ? joinHistory(day.value, live) : live;
    return {
      samples: bucketActivity(joined, INDICATOR_BUCKET_MS['24h']),
      coverage: day.state === 'ready' ? 'history' : 'since-open',
      gap: gapOf(day),
    };
  });
  const indicatorCpu = createMemo<IndicatorData<CpuStat>>(() => {
    const live = cpuStats();
    const range = indicatorRange();
    const day = dayCpu();
    if (range === '1h')
      return {
        samples: live,
        coverage: live.length > 1 && live[0]!.t <= clock() - 50 * 60_000 ? 'history' : 'since-open',
        gap: day.state === 'unavailable' ? day.gap : null,
      };
    const joined = day.state === 'ready' ? joinHistory(day.value, live) : live;
    return {
      samples: bucketCpu(joined, INDICATOR_BUCKET_MS['24h']),
      coverage: day.state === 'ready' ? 'history' : 'since-open',
      gap: gapOf(day),
    };
  });

  const rangeSpan = createMemo(() => {
    const to = clock();
    return { from: to - RANGE_MS[range()], to };
  });

  let readToken = 0;
  const readDrillDown = () => {
    const token = ++readToken;
    const r = range();
    batch(() => {
      setHistory(LOADING);
      setExecutorHistory(LOADING);
      setAccountHistory(LOADING);
      setOperatorHistory(LOADING);
    });
    const guard =
      <T>(set: (f: Feed<T>) => void) =>
      (feed: Feed<T>) => {
        if (token === readToken) set(feed);
      };
    const fail = (e: unknown) => ({ state: 'error' as const, message: String(e) });
    void services.balanceHistory(r).catch(fail).then(guard(setHistory));
    void services.executorHistory(r).catch(fail).then(guard(setExecutorHistory));
    void services.accountHistory(r).catch(fail).then(guard(setAccountHistory));
    void services.operatorHistory(r).catch(fail).then(guard(setOperatorHistory));
  };

  return {
    activityState,
    latest,
    span,
    coveredFrom,
    recordedFrom: () => {
      version();
      return buffer.firstFrameAt;
    },
    sessionsSeries,
    burnSeries,
    burn,
    machineSeries,
    machines,
    balance,
    pool,
    headline,
    balanceWord,
    header,
    stripLabel,
    remedies,
    accounts,
    waitingOnYou: () => services.waiting()?.sessions ?? null,
    waitingSeries,
    oldestWaitSeconds,
    responseTimes,
    responseStat,
    executorCpu,
    executorCounts,
    executorLabel,
    cpu,
    cpuStats,
    cpuNow,
    cpuMaxGapMs: Math.max(3 * services.pollMs, 180_000),
    cpuWords,
    isOpen,
    focus,
    cameFrom: focusSignal,
    userOpened,
    indicatorRange,
    setIndicatorRange(next) {
      if (next === indicatorRange()) return;
      setIndicatorRangeSignal(next);
      setClock(now());
      if (next === '24h') readDay();
    },
    indicatorSpan,
    indicatorActivity,
    indicatorCpu,
    cpuView,
    setCpuView(view) {
      setCpuViewSignal(view);
      saveFleetCpuViewSetting(view);
    },
    activitySpan,
    setActivitySpan(span) {
      if (span === activitySpan()) return;
      setActivitySpanSignal(span);
      setClock(now());
      readSpan();
    },
    spanActivity,
    spanAttention,
    spanResponses,
    policies: () => ({ today: policiesToday(), span: policiesSpan() }),
    practicalLimit: limit,
    todayStart,
    open(next: DialogView = 'overview', at: Indicator | null = null) {
      batch(() => {
        setClock(now());
        setFocusSignal(at);
        setUserOpened(null);
        setPath(next === 'overview' ? [] : ['capacity', `factor:${next}`]);
        setOpen(true);
      });
      readDay();
      void services
        .accounts()
        .catch(e => ({ state: 'error', message: String(e) }) as const)
        .then(setAccounts);
      void readBalance();
      readDrillDown();
    },
    close() {
      setOpen(false);
    },
    view,
    path,
    toggleNode(level, id) {
      const p = path();
      const opening = p[level] !== id;
      batch(() => {
        // "Came from this tile" lasts until the user opens a node.
        setFocusSignal(null);
        setUserOpened(opening ? id : null);
        setPath(opening ? [...p.slice(0, level), id] : p.slice(0, level));
      });
    },
    closeNode(level) {
      setPath(path().slice(0, level));
    },
    collapseAll() {
      setPath([]);
    },
    openPath(next) {
      batch(() => {
        setFocusSignal(null);
        setUserOpened(null);
        setPath([...next]);
      });
    },
    tokensByModel,
    sessionsBreakdown: breakdown,
    responseHistogram: histogram,
    gitActivity: git,
    select(next) {
      setPath(next === 'overview' ? [] : ['capacity', `factor:${next}`]);
    },
    range,
    setRange(next) {
      if (next === range()) return;
      setRangeSignal(next);
      setClock(now());
      readDrillDown();
    },
    history,
    executorHistory,
    accountHistory,
    operatorHistory,
    rangeSpan,
    runRemedy(remedy) {
      setOpen(false);
      // An inline remedy is accepted first; the server answers where to go
      // (the away-hours remedy: its Manager conversation).
      // A remedy without a page (`href: null`) opens nothing.
      if (!remedy.runs_inline) {
        if (remedy.href) services.navigate(remedy.href);
        return;
      }
      void services
        .acceptRemedy(remedy)
        .catch(e => ({ state: 'error' as const, message: String(e) }))
        .then(r => {
          const href = r.state === 'ready' ? r.value.href : remedy.href;
          if (href) services.navigate(href);
        });
    },
    navigate(path) {
      setOpen(false);
      services.navigate(path);
    },
    refresh: readBalance,
    now,
  };
}

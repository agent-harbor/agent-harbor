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
import {
  LOADING,
  RANGE_MS,
  balanceHeadline,
  poolAny,
  type AccountUsageSeries,
  type ActivityFrame,
  type BalanceHistory,
  type BalancePool,
  type BalanceSnapshot,
  type ExecutorCpuSeries,
  type Factor,
  type Feed,
  type RemedySummary,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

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
  /** The balance headline, `null` until the balance is ready. */
  headline: Accessor<string | null>;
  /** The strip's balance word: the binding resource, "Balanced", "Unknown". */
  balanceWord: Accessor<string | null>;
  /** The tray header line (Fleet-Popup.md § Header): "12 active on 5 machines · 3.4k tok/s · 88%". */
  header: Accessor<string>;
  /** The strip's accessible name: every glance value in words. */
  stripLabel: Accessor<string>;
  remedies: Accessor<Feed<RemedySummary[]>>;
  accounts: Accessor<Feed<AccountsSummary>>;
  waitingOnYou: Accessor<number | null>;

  // The dialog.
  isOpen: Accessor<boolean>;
  open(view?: DialogView): void;
  close(): void;
  view: Accessor<DialogView>;
  select(view: DialogView): void;
  range: Accessor<SummaryRange>;
  setRange(range: SummaryRange): void;
  history: Accessor<Feed<BalanceHistory>>;
  executorHistory: Accessor<Feed<ExecutorCpuSeries[]>>;
  accountHistory: Accessor<Feed<AccountUsageSeries[]>>;
  /** The drill-down's span for the range, ending now. */
  rangeSpan: Accessor<{ from: number; to: number }>;
  /** Runs a remedy's action: its page, or the inbox for an inline one. */
  runRemedy(remedy: RemedySummary): void;
  navigate(path: string): void;
  /** Re-reads the balance and the remedies now. */
  refresh(): Promise<void>;
  now(): number;
}

const FACTOR_WORD: Record<string, string> = {
  inference: 'Inference',
  compute: 'Compute',
  backlog: 'Backlog',
};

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
  const [isOpen, setOpen] = createSignal(false);
  const [view, setView] = createSignal<DialogView>('overview');
  const [range, setRangeSignal] = createSignal<SummaryRange>('24h');
  const [history, setHistory] = createSignal<Feed<BalanceHistory>>(LOADING);
  const [executorHistory, setExecutorHistory] = createSignal<Feed<ExecutorCpuSeries[]>>(LOADING);
  const [accountHistory, setAccountHistory] = createSignal<Feed<AccountUsageSeries[]>>(LOADING);

  const unsubscribe = services.subscribeActivity({
    frame(frame) {
      const at = now();
      buffer.push(frame, at);
      batch(() => {
        setLatest(frame);
        setActivityState('live');
        setClock(at);
        setVersion(v => v + 1);
      });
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
        ? 'idle: no active sessions'
        : position === 'stalled'
          ? 'stalled: sessions active, no tokens'
          : percent === null
            ? 'no target set'
            : position === 'above'
              ? `above target: ${percent}% of ${target}`
              : position === 'below'
                ? `below target: ${percent}% of ${target}`
                : `on target: ${percent}% of ${target}`;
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
  const headline = createMemo(() => {
    const p = pool();
    return p ? balanceHeadline(p) : null;
  });
  const balanceWord = createMemo(() => {
    const p = pool();
    if (!p) return null;
    if (p.state === 'balanced') return 'Balanced';
    if (p.state === 'unknown') return 'Unknown';
    return p.state
      .split('+')
      .map(r => FACTOR_WORD[r] ?? r)
      .join(' + ');
  });

  const header = createMemo(() => {
    const f = latest();
    if (!f) return activityState() === 'unavailable' ? 'Fleet activity unavailable' : 'Connecting…';
    const parts: string[] = [];
    const m = machines();
    const count = m ? m.online + m.offline : 0;
    parts.push(
      m
        ? `${f.activeAgents} active on ${count} machine${count === 1 ? '' : 's'}`
        : `${f.activeAgents} active`,
    );
    parts.push(`${formatRate(f.tokensPerSec)} tok/s`);
    const b = burn();
    if (b?.percent != null) parts.push(`${b.percent}% of target`);
    let line = parts.join(' · ');
    if (f.degraded) line += ' · this machine only (fleet reporting unavailable)';
    return line;
  });

  const stripLabel = createMemo(() => {
    const parts: string[] = [];
    const f = latest();
    const state = activityState();
    if (!f)
      parts.push(state === 'unavailable' ? 'fleet activity unavailable' : 'fleet activity loading');
    else {
      parts.push(`${f.activeAgents} active session${f.activeAgents === 1 ? '' : 's'}`);
      const b = burn();
      if (b) parts.push(`burning ${b.rateText} tokens per second, ${b.detail}`);
      if (state === 'disconnected') parts.push('feed reconnecting');
    }
    const h = headline();
    parts.push(
      h ?? (balance().state === 'unavailable' ? 'balance not reported' : 'balance loading'),
    );
    return `Fleet: ${parts.join('; ')}. Open the fleet overview`;
  });

  const readBalance = async () => {
    const [b, r] = await Promise.all([
      services.balance().catch(e => ({ state: 'error', message: String(e) }) as const),
      services.remedies().catch(e => ({ state: 'error', message: String(e) }) as const),
    ]);
    // A failed re-read keeps the last good value (TDP-AREQ12's rule).
    setBalance(prev => (b.state === 'error' && prev.state === 'ready' ? prev : b));
    setRemedies(prev => (r.state === 'error' && prev.state === 'ready' ? prev : r));
  };
  void readBalance();
  if (services.pollMs > 0) {
    const timer = setInterval(() => {
      setClock(now());
      void readBalance();
    }, services.pollMs);
    onCleanup(() => clearInterval(timer));
  }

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
    waitingOnYou: () => services.waitingOnYou(),
    isOpen,
    open(next: DialogView = 'overview') {
      batch(() => {
        setClock(now());
        setView(next);
        setOpen(true);
      });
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
    select(next) {
      setView(next);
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
    rangeSpan,
    runRemedy(remedy) {
      setOpen(false);
      services.navigate(remedy.href);
    },
    navigate(path) {
      setOpen(false);
      services.navigate(path);
    },
    refresh: readBalance,
    now,
  };
}

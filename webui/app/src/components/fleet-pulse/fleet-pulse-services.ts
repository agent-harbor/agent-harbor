/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the fleet pulse's ViewModel may reach (specs/WebUI-Testing-
 * Architecture.md, WTA-AREQ3/4): the reads of the fleet summary
 * (specs/Fleet-Balance/Fleet-Summary.md § Data sources and gaps), each one
 * the source that section names for it, and navigation. Production builds
 * them in `live-services.ts` over the REST API; Storybook and tests in
 * `stand-ins/fleet-pulse.ts`. A read the server does not serve answers
 * `{ state: 'unavailable', gap }` and the View shows the designed
 * unavailable state: no service invents a number.
 *
 * Types only.
 */

import type { AccountsSummary } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import type { ExecutorCpu } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import type { CpuStat } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import type {
  ActivityFrame,
  ActivitySample,
  AccountUsageSeries,
  BalanceHistory,
  BalanceSnapshot,
  ExecutorCpuSeries,
  Feed,
  RemedySummary,
  GitActivity,
  TokensByModel,
  OperatorAttention,
  OperatorHistory,
  ResponseHistogram,
  SessionsBreakdown,
  PoliciesCodified,
  ResponseTimes,
  SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

/** The sessions waiting for input now. */
export interface WaitingNow {
  sessions: number;
  /** When the longest-waiting item entered the inbox (ms), `null` with none. */
  oldestEnteredAt: number | null;
}

/** Where the activity stream delivers. */
export interface ActivitySink {
  /** A frame of `GET /api/v1/metrics/tokens?scope=fleet`, received now. */
  frame(frame: ActivityFrame): void;
  /** The server has no activity stream (`501`, `404`): the `activity` gap. */
  unavailable(): void;
  /** The stream dropped; it reconnects by itself. */
  disconnected(message: string): void;
}

export interface FleetPulseServices {
  /** Subscribes to the activity stream; returns the unsubscribe. */
  subscribeActivity(sink: ActivitySink): () => void;
  /** The activity before the page opened (`GET /api/v1/metrics/tokens/history`, a gap today). */
  activityHistory(from: number, to: number): Promise<Feed<ActivitySample[]>>;
  /** The balance snapshot (`GET /api/v1/fleet/balance`). */
  balance(): Promise<Feed<BalanceSnapshot>>;
  /** The offered remedies, ranked (`GET /api/v1/fleet/remedies?status=offered`). */
  remedies(): Promise<Feed<RemedySummary[]>>;
  /** The pool `any`'s balance history over the range (`GET /api/v1/fleet/balance/history`). */
  balanceHistory(range: SummaryRange): Promise<Feed<BalanceHistory>>;
  /** Each executor's CPU utilization over the range (`?detail=executors`). */
  executorHistory(range: SummaryRange): Promise<Feed<ExecutorCpuSeries[]>>;
  /** The operator response latency and who answered over the range (gap G7). */
  operatorHistory(range: SummaryRange): Promise<Feed<OperatorHistory>>;
  /**
   * The operator's attention per hour over `from`..`to`, by surface (the
   * local daemon only: `GET /api/v1/operator/attention`, gap G8).
   */
  operatorAttention(from: number, to: number): Promise<Feed<OperatorAttention>>;
  /** Policies codified from operator interviews over `from`..`to` (`GET /api/v1/operator/policies/codified`, gap G9). */
  policiesCodified(from: number, to: number): Promise<Feed<PoliciesCodified>>;
  /** Tokens and their API-rate equivalent per model over `from`..`to` (`GET /api/v1/metrics/tokens/by-model`, gap G10). */
  tokensByModel(from: number, to: number): Promise<Feed<TokensByModel>>;
  /** Working and waiting sessions now, per project and agent (`GET /api/v1/sessions/breakdown`, gap G11). */
  sessionsBreakdown(): Promise<Feed<SessionsBreakdown>>;
  /** The answer-time distribution over `range` (`GET /api/v1/inbox/response-times/histogram`, gap G12). */
  responseHistogram(range: SummaryRange): Promise<Feed<ResponseHistogram>>;
  /** Commits and changed lines per repository and language over `from`..`to` (`GET /api/v1/operator/git-activity`, gap G13). */
  gitActivity(from: number, to: number): Promise<Feed<GitActivity>>;
  /**
   * Accepts a remedy that runs inline (`POST /api/v1/fleet/remedies/{id}/accept`):
   * the server carries it out and answers with where to go next, e.g. the
   * Manager conversation `operator.away_work` opens (`/c/<id>`, Away-Hours.md).
   */
  acceptRemedy(remedy: RemedySummary): Promise<Feed<{ href: string | null }>>;
  /** The Accounts row (`GET /api/v1/account-limits`). */
  accounts(): Promise<Feed<AccountsSummary>>;
  /** Each account's binding window over the range (`GET /api/v1/account-limits/{id}/history`). */
  accountHistory(range: SummaryRange): Promise<Feed<AccountUsageSeries[]>>;
  /**
   * Sessions waiting for the operator's input now: the inbox's distinct
   * sessions and when the longest-waiting one entered it (`GET /api/v1/inbox`,
   * the app's InboxContext); reactive, `null` unknown.
   */
  waiting(): WaitingNow | null;
  /** How quickly the operator answers (`GET /api/v1/inbox/response-times?window=24h`, gap G6). */
  responseTimes(): Promise<Feed<ResponseTimes>>;
  /**
   * The executors available and in all (`GET /api/v1/executors/summary`, the
   * read the navbar's "N/M executors" badge shares: services/executor-summary.ts).
   */
  executorCount(): Promise<Feed<{ available: number; total: number }>>;
  /** Each executor's latest CPU sample (`GET /api/v1/fleet/executors/cpu`, gap G4). */
  executorCpu(): Promise<Feed<ExecutorCpu[]>>;
  /**
   * The fleet's CPU over `from`..`to`, one sample a minute: the average,
   * highest and lowest load of the online executors and the counts
   * (`GET /api/v1/fleet/executors/cpu/history`, gap G4).
   */
  executorCpuHistory(from: number, to: number): Promise<Feed<CpuStat[]>>;
  navigate(path: string): void;
  /** The clock; default `Date.now`. */
  now?: () => number;
  /** How often the balance and the remedies are re-read while on screen (ms); 0 never. */
  pollMs: number;
}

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
import type {
  ActivityFrame,
  ActivitySample,
  AccountUsageSeries,
  BalanceHistory,
  BalanceSnapshot,
  ExecutorCpuSeries,
  Feed,
  RemedySummary,
  SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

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
  /** Each executor's CPU utilisation over the range (`?detail=executors`). */
  executorHistory(range: SummaryRange): Promise<Feed<ExecutorCpuSeries[]>>;
  /** The Accounts row (`GET /api/v1/account-limits`). */
  accounts(): Promise<Feed<AccountsSummary>>;
  /** Each account's binding window over the range (`GET /api/v1/account-limits/{id}/history`). */
  accountHistory(range: SummaryRange): Promise<Feed<AccountUsageSeries[]>>;
  /** Work waiting on the operator: the inbox's item count (`GET /api/v1/inbox`); reactive, `null` unknown. */
  waitingOnYou(): number | null;
  navigate(path: string): void;
  /** The clock; default `Date.now`. */
  now?: () => number;
  /** How often the balance and the remedies are re-read while on screen (ms); 0 never. */
  pollMs: number;
}

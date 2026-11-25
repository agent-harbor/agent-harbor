/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the account limits page (`/portal/account-limits`,
 * specs/Account-Limits-Dashboard.md) is given (WTA-AREQ4): the daemon's
 * account-limits reads and refreshes, its event stream, and where the
 * chosen order is kept. The live set is the REST client, the browser's
 * `EventSource` and `localStorage`; a story or test supplies stand-ins
 * (`stand-ins/account-limits.ts`).
 */

import type { AccountLimitsEvent } from '@agent-harbor/rest-client';

import type { apiClient } from '../../lib/api';

export type AccountLimitsApi = Pick<
  typeof apiClient,
  'listAccountLimits' | 'getAccountLimits' | 'refreshAccountLimits'
>;

/** An open event stream. */
export interface AccountLimitsStream {
  close(): void;
  /** Called when the stream drops or is refused. */
  onError(listener: () => void): void;
  /** True once the browser gave up on the stream for good (a refused one). */
  closedForGood(): boolean;
}

export interface AccountLimitsPageServices {
  api: AccountLimitsApi;
  /**
   * Open the event stream (`GET /api/v1/account-limits/events`); `undefined`
   * when no stream can be opened here (the page polls instead).
   */
  subscribe: (onEvent: (event: AccountLimitsEvent) => void) => AccountLimitsStream | undefined;
  /** The order chosen on this browser (AL28). Either call may throw (no storage). */
  sortPreference: { read(): string | null; write(value: string): void };
}

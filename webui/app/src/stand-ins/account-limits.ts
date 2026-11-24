/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in services for the account limits page (WTA-AREQ10): the Claude
 * accounts the task details stand-in serves (`work-api` running out of its
 * 5-hour window, `backup` with room), a live stream that delivers their
 * snapshot, and refreshes the daemon accepts. A story can make the window
 * unsigned (the sign-in notice), the list unreadable, or the stream absent
 * (the page polls).
 */

import type { AccountLimitsEvent } from '@agent-harbor/rest-client';

import { DATA_AUTH_REQUIRED_PROBLEM } from '../lib/chat-history-access';
import type { AccountLimitsPageServices } from '../pages/account-limits/services';
import { defaultStandInAccount } from './task-details-account';

export interface StandInAccountLimitsOptions {
  /** `sign-in`: this window is not signed in to the daemon; `error`: the list cannot be read. */
  failure?: 'sign-in' | 'error';
  /** No event stream (the page polls). */
  noStream?: boolean;
  /** The order saved on this browser. */
  savedSort?: string;
}

export function createStandInAccountLimitsServices(
  options: StandInAccountLimitsOptions = {},
): AccountLimitsPageServices {
  const list = () => defaultStandInAccount().limits;
  const fail = () => {
    if (options.failure === 'sign-in') {
      throw Object.assign(new Error('Sign in required'), {
        status: 401,
        apiError: { type: DATA_AUTH_REQUIRED_PROBLEM },
      });
    }
    if (options.failure === 'error') throw new Error('The daemon is not reachable');
  };
  let saved = options.savedSort ?? null;
  return {
    api: {
      listAccountLimits: async () => {
        fail();
        return list();
      },
      getAccountLimits: async accountId => {
        fail();
        const account = list().accounts.find(a => a.account_id === accountId);
        if (!account) throw new Error(`No account ${accountId}`);
        return account;
      },
      refreshAccountLimits: async accountId => ({
        status: 'accepted',
        accepted: {
          refresh_id: 'refresh-1',
          accounts: accountId ? [accountId] : list().accounts.map(a => a.account_id),
        },
      }),
    },
    subscribe: onEvent => {
      if (options.noStream || options.failure) return undefined;
      let closed = false;
      queueMicrotask(() => {
        if (!closed) onEvent({ type: 'snapshot', data: list() } as AccountLimitsEvent);
      });
      return {
        close: () => {
          closed = true;
        },
        onError: () => undefined,
        closedForGood: () => closed,
      };
    },
    sortPreference: {
      read: () => saved,
      write: value => {
        saved = value;
      },
    },
  };
}

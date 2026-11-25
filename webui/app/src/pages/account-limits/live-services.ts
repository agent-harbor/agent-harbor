/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The account limits page's live services: the REST client, its
 * `EventSource` stream, and `localStorage` for the chosen order.
 */

import { apiClient } from '../../lib/api';
import { SORT_STORAGE_KEY } from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';
import type { AccountLimitsPageServices } from './services';

export function createLiveAccountLimitsPageServices(): AccountLimitsPageServices {
  return {
    api: apiClient,
    subscribe: onEvent => {
      if (typeof EventSource === 'undefined') return undefined;
      try {
        const source = apiClient.subscribeAccountLimits(onEvent);
        return {
          close: () => source.close(),
          onError: listener => source.addEventListener('error', listener),
          closedForGood: () => source.readyState === EventSource.CLOSED,
        };
      } catch {
        return undefined;
      }
    },
    sortPreference: {
      read: () =>
        typeof window === 'undefined' ? null : window.localStorage.getItem(SORT_STORAGE_KEY),
      write: value => window.localStorage.setItem(SORT_STORAGE_KEY, value),
    },
  };
}

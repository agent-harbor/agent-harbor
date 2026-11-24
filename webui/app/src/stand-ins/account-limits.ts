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

import type {
  AccountLimits,
  AccountLimitsEvent,
  AccountLimitsList,
  AccountLimitsView,
  AccountLimitWindow,
} from '@agent-harbor/rest-client';

import { DATA_AUTH_REQUIRED_PROBLEM } from '../lib/chat-history-access';
import type { AccountLimitsPageServices } from '../pages/account-limits/services';
import { defaultStandInAccount } from './task-details-account';

const MINUTE = 60_000;

function limitWindow(
  now: number,
  kind: 'rolling_5h' | 'weekly',
  usedPercent: number,
  resetInMin: number,
): AccountLimitWindow {
  return {
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: usedPercent,
    used: null,
    limit_value: null,
    unit: null,
    status: usedPercent >= 100 ? 'exhausted' : usedPercent >= 80 ? 'warning' : 'ok',
    reset_at_ms: now + resetInMin * MINUTE,
    window_seconds: kind === 'rolling_5h' ? 18_000 : 604_800,
    observed_at_ms: now - MINUTE,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'laptop',
  };
}

const PROVIDERS = [
  { agent: 'claude', provider: 'anthropic', plan: 'max_20x' },
  { agent: 'codex', provider: 'openai', plan: 'pro' },
  { agent: 'gemini', provider: 'google', plan: 'ultra' },
] as const;

/**
 * `count` accounts across Claude, Codex and Gemini with mixed severities: most
 * with room, some near a cap, one exhausted until its reset, one whose
 * credential the provider refused (its row carries the re-authenticate
 * guidance), one whose credential expires within the hour, and one of a kind
 * with no limit source (the "no usage limits" guidance).
 */
export function standInAccounts(count: number, now = Date.now()): AccountLimits[] {
  return Array.from({ length: count }, (_, i): AccountLimits => {
    const { agent, provider, plan } = PROVIDERS[i % PROVIDERS.length]!;
    const name = `${agent}-${String(i + 1).padStart(2, '0')}`;
    const used = [12, 35, 58, 84, 97, 100, 41, 66, 23, 91][i % 10]!;
    const refused = i === 4;
    const noSource = i === count - 1;
    return {
      account_id: `${agent}:${name}`,
      agent,
      name,
      limit_provider: noSource ? 'unknown' : provider,
      plan_tier: plan,
      signed_in: refused ? 'invalid' : 'signed_in',
      availability:
        used >= 100
          ? { state: 'at', available_at_ms: now + 95 * MINUTE, reason: 'rolling_5h', stale: false }
          : { state: 'now', available_at_ms: null, reason: null, stale: false },
      windows: noSource
        ? []
        : [
            limitWindow(now, 'rolling_5h', used, 30 + ((i * 37) % 270)),
            limitWindow(now, 'weekly', Math.round(used / 3), 1_440 + i * 600),
          ],
      credentials:
        i === 2
          ? [
              {
                device_id: 'laptop',
                signed_in: 'signed_in',
                credential_kind: 'oauth',
                access_expires_at_ms: now + 40 * MINUTE,
                refresh_expires_at_ms: now + 45 * MINUTE,
                issued_token_expires_at_ms: null,
                session_expires_at_ms: null,
                plan_tier: plan,
                last_verified_at_ms: now - 10 * MINUTE,
                last_verify_result: 'ok',
                refresh_urgency: 'expiry-re-login',
                factors: [],
                observed_at_ms: now - MINUTE,
                source: 'registry',
              },
            ]
          : [],
      collectors: refused
        ? [
            {
              collector: 'usage_api',
              last_outcome: 'invalid',
              last_success_at_ms: now - 6 * 60 * MINUTE,
              next_due_at_ms: null,
              backoff_until_ms: null,
            },
          ]
        : [],
      no_limit_source: noSource,
    };
  });
}

export interface StandInAccountLimitsOptions {
  /**
   * `sign-in`: this window is not signed in to the daemon; `error`: the list
   * cannot be read; `loading`: the first list never arrives.
   */
  failure?: 'sign-in' | 'error' | 'loading';
  /** The accounts (default: the task details stand-in's two Claude accounts). */
  accounts?: AccountLimits[];
  /** The view the daemon serves (the hub's, or its local fallback). */
  view?: AccountLimitsView;
  /** Accounts a refresh is running on (each row says "Refreshing…"). */
  refreshing?: string[];
  /** No event stream (the page polls). */
  noStream?: boolean;
  /** The order saved on this browser. */
  savedSort?: string;
}

export function createStandInAccountLimitsServices(
  options: StandInAccountLimitsOptions = {},
): AccountLimitsPageServices {
  const list = (): AccountLimitsList => {
    const base = defaultStandInAccount().limits;
    const now = base.now_ms;
    const accounts = (options.accounts ?? base.accounts).map(account =>
      options.refreshing?.includes(account.account_id)
        ? { ...account, refreshing: { started_at_ms: now - 4_000, trigger: 'manual' } }
        : account,
    );
    return { ...base, accounts, ...(options.view ? { view: options.view } : {}) };
  };
  const fail = () => {
    if (options.failure === 'sign-in') {
      throw Object.assign(new Error('Sign in required'), {
        status: 401,
        apiError: { type: DATA_AUTH_REQUIRED_PROBLEM },
      });
    }
    if (options.failure === 'error') throw new Error('The daemon is not reachable');
  };
  const pending = () => options.failure === 'loading';
  let saved = options.savedSort ?? null;
  return {
    api: {
      listAccountLimits: () => {
        if (pending()) return new Promise(() => undefined);
        try {
          fail();
        } catch (caught) {
          return Promise.reject(caught);
        }
        return Promise.resolve(list());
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

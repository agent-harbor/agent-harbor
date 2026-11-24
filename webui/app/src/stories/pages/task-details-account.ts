/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The stand-in account services of the task details stories (Status-Row-And-Cost-Meter
 * M12c, WPAR-AREQ3, WPAR-AREQ4): the account limits, the account picker and the switch,
 * answered in the contract's shapes, the same fixtures the Playwright spec
 * `status-row-parity-account-switch.spec.ts` serves through the mock server. A story
 * that declares no account (every story but the account ones) has no runway chip, as
 * the page has no account service then (`TaskDetailsPageServices.account`).
 *
 * Nothing here computes a figure: the runway, the rows and the refusal words are the
 * page's own view models over these answers (specs/Session-Viewer-Status-Bar.md § Runway).
 */

import {
  ApiClientError,
  type AccountLimitsList,
  type AccountPickerItems,
  type AccountSwitchRefusalReason,
  type AccountSwitchRequest,
  type AccountSwitchResponse,
  type ApiError,
  type SessionEvent,
} from '@agent-harbor/rest-client';
import type { AccountPopupServices } from '@agent-harbor/webui-shared/viewmodel/account-popup-vm';

import type { TaskDetailsFixture } from './task-details-mock-services';

/** What a story's account answers: the limits, the picker and how the switch answers. */
export interface StandInAccountFixture {
  /** The session's account, as its latest `llm_usage` record names it. */
  current: string;
  /** `GET /api/v1/account-limits`. */
  limits: AccountLimitsList;
  /** `GET /api/v1/account-picker?agent=..&sessionId=..`. */
  picker: AccountPickerItems;
  /** The reason the switch is refused with `409`; absent: the switch succeeds to the chosen account. */
  refuse?: AccountSwitchRefusalReason;
}

/** The refusal's words in the body (`AccountSwitchRefusal.message`), as the hub words them. */
const REFUSAL_MESSAGES: Record<AccountSwitchRefusalReason, string> = {
  pinned: 'the session was launched with a named account',
  no_alternate: 'no other account can take the session',
  target_not_permitted: 'the repository policy does not permit that account',
};

/** Unix ms `minutes` from `base`, the instant a served reset or exhaustion names. */
const at = (base: number, minutes: number, extraMs = 0) => base + minutes * 60_000 + extraMs;

/** One served window of an account (`AccountLimitWindow`). */
function limitWindow(base: number, kind: string, used: number, resetInMin: number) {
  return {
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: used,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: at(base, resetInMin, 90_000),
    window_seconds: null,
    observed_at_ms: base,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'laptop',
  };
}

/** One served account of the Claude agent (`AccountLimits`), with its runway. */
function claudeAccount(
  base: number,
  name: string,
  windows: ReturnType<typeof limitWindow>[],
  runway: Record<string, unknown>,
) {
  return {
    account_id: `claude:${name}`,
    agent: 'claude',
    name,
    limit_provider: 'anthropic',
    plan_tier: 'max_20x',
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows,
    credentials: [],
    collectors: [],
    no_limit_source: false,
    runway,
  };
}

/**
 * The default account answers: the session's account `work-api` runs out of its 5-hour
 * window in about 100 minutes, the weekly window is not the binding one; `backup` has
 * room. Each figure is served; the page derives the chip from it.
 */
export function defaultStandInAccount(
  overrides: Partial<StandInAccountFixture> = {},
  now = Date.now(),
): StandInAccountFixture {
  const limits: AccountLimitsList = {
    now_ms: now,
    accounts: [
      claudeAccount(
        now,
        'work-api',
        [limitWindow(now, 'rolling_5h', 62, 160), limitWindow(now, 'weekly', 31, 4560)],
        {
          rolling_5h: {
            state: 'exhausts_at',
            at_ms: at(now, 100, 90_000),
            rate_pct_per_hour: 22.8,
          },
          weekly: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 1.2 },
          binding: 'rolling_5h',
        },
      ),
      claudeAccount(
        now,
        'backup',
        [limitWindow(now, 'rolling_5h', 36, 125), limitWindow(now, 'weekly', 12, 4560)],
        {
          rolling_5h: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 3.4 },
          weekly: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 0.4 },
          binding: 'rolling_5h',
        },
      ),
    ],
  } as unknown as AccountLimitsList;
  const picker: AccountPickerItems = {
    agent: 'claude',
    pinned: false,
    strategies: [
      {
        name: 'balanced',
        title: 'Balanced (default)',
        description: 'Prefers preferred accounts, then weighs load, health and usage windows',
        default: true,
      },
      {
        name: 'highest-limit',
        title: 'Highest limit',
        description: 'The account with the most headroom first',
        default: false,
      },
      {
        name: 'round-robin',
        title: 'Round robin',
        description: 'The least recently used account first',
        default: false,
      },
    ],
    accounts: [
      {
        account: 'work-api',
        plan: 'Claude Max 20x',
        authMode: 'subscription',
        current: true,
        headroom: { window: '5h', remainingFraction: 0.38 },
        resetsAtMs: at(now, 160, 90_000),
        disabled: { reason: 'current', message: "this session's account now" },
      },
      {
        account: 'backup',
        plan: 'Claude Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: at(now, 125, 90_000),
        disabled: null,
      },
      {
        account: 'spare',
        plan: 'Claude Max 5x',
        authMode: 'subscription',
        current: false,
        headroom: { window: 'weekly', remainingFraction: 0 },
        resetsAtMs: at(now, 3000, 90_000),
        disabled: {
          reason: 'limited',
          message: 'weekly limit, resets in 2d 1h',
          untilMs: at(now, 3000, 90_000),
        },
      },
      {
        account: 'client-b',
        plan: null,
        authMode: 'api_key',
        current: false,
        headroom: null,
        resetsAtMs: null,
        disabled: { reason: 'policy', message: 'the repository policy does not permit it' },
      },
    ],
  } as AccountPickerItems;
  return { current: 'work-api', limits, picker, ...overrides };
}

/**
 * The session's `llm_usage` record naming its account: the page reads the session's
 * account from it (the same record the Playwright spec replays).
 */
export function llmUsageEvent(sessionId: string, account: string, completedAtMs: number) {
  return {
    type: 'llm_usage',
    sessionId,
    requestId: 'req-account-1',
    role: 'main',
    model: 'claude-opus-5-5',
    estimated: false,
    source: 'remote-proxy',
    account,
    startedAtMs: completedAtMs - 20_000,
    completedAtMs,
    timestamp: completedAtMs,
    usage: {
      source: 'proxy_response',
      inputTokens: 300,
      cacheReadInputTokens: 30_000,
      cacheCreationInputTokens: 2_000,
      cacheCreationEphemeral5mInputTokens: 2_000,
      cacheCreationEphemeral1hInputTokens: 0,
      outputTokens: 1_100,
    },
  } as unknown as SessionEvent;
}

/**
 * The fixture with its account: the account service's answers, and the session's
 * `llm_usage` record appended to its events, so the chip and the popup have the
 * account to read. Every other part of the fixture is unchanged.
 */
export function withStandInAccount(
  fixture: TaskDetailsFixture,
  account: StandInAccountFixture,
  now = Date.now(),
): TaskDetailsFixture {
  return {
    ...fixture,
    account,
    events: [...fixture.events, llmUsageEvent(fixture.session.id, account.current, now - 60_000)],
  };
}

/**
 * The page's account services over `account`: the reads answer the fixture; the switch
 * answers the chosen account, or refuses with the `409` body the hub sends.
 */
export function createStandInAccountServices(
  account: StandInAccountFixture,
  now: () => number = () => Date.now(),
): AccountPopupServices {
  return {
    listAccountLimits: async () => account.limits,
    getAccountPicker: async () => account.picker,
    postAccountSwitch: async (
      _sessionId: string,
      request: AccountSwitchRequest,
    ): Promise<AccountSwitchResponse> => {
      if (account.refuse) {
        const body = { reason: account.refuse, message: REFUSAL_MESSAGES[account.refuse] };
        throw new ApiClientError(body.message, 409, body as unknown as ApiError);
      }
      return {
        previous_account: account.current,
        account: request.target_account ?? 'backup',
        strategy: request.target_account ? null : (request.strategy ?? 'balanced'),
      };
    },
    now,
  };
}

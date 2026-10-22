/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account-Limits-Dashboard AL5 — the `AccountLimitsDashboard` component.
 *
 * Renders the real component over models built by the real view model
 * (`toDashboardModel`), in jsdom, and checks what the pure view model tests
 * cannot: that the once-a-second rebuild of the model updates the existing DOM
 * instead of replacing it (an expanded "more devices" stays open, a re-ordered
 * card is the same element), that wire text is rendered as text, never as
 * markup, and that the meters and controls carry their accessible names.
 * No mocks: the component is presentational and takes the model as a prop.
 * Every account name and device id is an invented fixture.
 */

import { createSignal } from 'solid-js';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';
import type {
  AccountCredentialFacts,
  AccountLimitWindow,
  AccountLimits,
} from '@agent-harbor/rest-client';

import { AccountLimitsDashboard } from '../AccountLimitsDashboard';
import {
  DEFAULT_FILTERS,
  toDashboardModel,
  type AccountLimitsSortMode,
  type DashboardModel,
} from '../../../viewmodel/account-limits-vm';

const SECOND = 1_000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
/** 2026-10-21T12:00:00Z. */
const NOW = Date.UTC(2026, 9, 21, 12, 0, 0);
const UTC = { clock: { timeZone: 'UTC', locale: 'en-GB' } };

function window(overrides: Partial<AccountLimitWindow> = {}): AccountLimitWindow {
  return {
    window_kind: 'rolling_5h',
    scope: '',
    label: null,
    used_percent: 40,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: NOW + 10 * MINUTE,
    window_seconds: 18_000,
    observed_at_ms: NOW - 3 * MINUTE,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: 'anthropic-ratelimit-unified',
    device_id: 'device-a',
    ...overrides,
  };
}

function facts(deviceId: string, observedAt: number): AccountCredentialFacts {
  return {
    device_id: deviceId,
    signed_in: 'signed_in',
    credential_kind: 'rotating-token',
    access_expires_at_ms: NOW + 6 * HOUR,
    refresh_expires_at_ms: null,
    issued_token_expires_at_ms: null,
    session_expires_at_ms: null,
    plan_tier: 'max',
    last_verified_at_ms: null,
    last_verify_result: null,
    refresh_urgency: 'none',
    factors: [],
    observed_at_ms: observedAt,
    source: 'legacy_accounts_toml',
  };
}

function account(
  id: string,
  overrides: Partial<AccountLimits> = {},
  windows: AccountLimitWindow[] = [window()],
): AccountLimits {
  const [agent, name] = id.split(':') as [string, string];
  return {
    account_id: id,
    agent,
    name,
    limit_provider: 'anthropic',
    plan_tier: null,
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows,
    credentials: [],
    collectors: [],
    no_limit_source: false,
    ...overrides,
  };
}

/** Render the dashboard over a model the test replaces, as the route does every second. */
function renderDashboard(initial: DashboardModel, sort: AccountLimitsSortMode = 'provider') {
  const [model, setModel] = createSignal(initial);
  render(() => (
    <AccountLimitsDashboard
      model={model()}
      sort={sort}
      onSortChange={() => {}}
      filters={DEFAULT_FILTERS}
      onFiltersChange={() => {}}
      live="live"
    />
  ));
  return setModel;
}

afterEach(() => cleanup());

describe('AccountLimitsDashboard', () => {
  it('updates the existing cards in place on every rebuild, so an expanded device stays open', () => {
    const accounts = [
      account('claude:work-a', {
        credentials: [facts('device-a', NOW - MINUTE), facts('device-b', NOW - HOUR)],
      }),
      account('claude:work-b'),
    ];
    const setModel = renderDashboard(
      toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC),
    );

    const card = screen.getByTestId('account-limits-card-claude-work-a');
    const meter = screen.getByTestId('limit-window-claude-work-a-rolling_5h-');
    const reset = screen.getByTestId('limit-window-claude-work-a-rolling_5h--reset');
    expect(reset.textContent).toBe('resets in 10m 00s');
    const more = card.querySelector('details');
    expect(more?.textContent).toContain('1 more device');
    more!.open = true;

    // The route's one-second tick: a brand-new model with new objects.
    setModel(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW + SECOND, UTC));

    expect(screen.getByTestId('account-limits-card-claude-work-a')).toBe(card);
    expect(screen.getByTestId('limit-window-claude-work-a-rolling_5h-')).toBe(meter);
    expect(reset.textContent).toBe('resets in 9m 59s');
    expect(card.querySelector('details')).toBe(more);
    expect(more!.open).toBe(true);
  });

  it('moves, rather than recreates, a card whose place in the availability order changes', () => {
    const accounts = [
      account('claude:work-a', {}, [window({ used_percent: 10 })]),
      account('claude:work-b', {}, [window({ used_percent: 50 })]),
    ];
    const setModel = renderDashboard(
      toDashboardModel(accounts, 'availability', DEFAULT_FILTERS, NOW, UTC),
      'availability',
    );
    const order = () =>
      [...document.querySelectorAll('[data-testid^="account-limits-card-"]')].map(card =>
        card.getAttribute('data-account-id'),
      );
    expect(order()).toEqual(['claude:work-a', 'claude:work-b']);
    const workA = screen.getByTestId('account-limits-card-claude-work-a');

    // work-a's usage rises above work-b's (an SSE window_updated).
    const updated = [account('claude:work-a', {}, [window({ used_percent: 90 })]), accounts[1]!];
    setModel(toDashboardModel(updated, 'availability', DEFAULT_FILTERS, NOW + SECOND, UTC));

    expect(order()).toEqual(['claude:work-b', 'claude:work-a']);
    expect(screen.getByTestId('account-limits-card-claude-work-a')).toBe(workA);
    expect(screen.getByTestId('limit-window-claude-work-a-rolling_5h--percent').textContent).toBe(
      '90%',
    );
  });

  it('renders wire text as text, never as markup', () => {
    const hostile = '<img src="x" onerror="window.__al5Xss = true">';
    renderDashboard(
      toDashboardModel(
        [
          account('claude:work-a', { name: hostile, plan_tier: hostile }, [
            window({ window_kind: 'other', label: hostile, device_id: hostile }),
          ]),
        ],
        'provider',
        DEFAULT_FILTERS,
        NOW,
        UTC,
      ),
    );
    const card = screen.getByTestId('account-limits-card-claude-work-a');
    expect(card.querySelector('img')).toBeNull();
    expect(card.textContent).toContain(hostile);
    expect((globalThis as { __al5Xss?: boolean }).__al5Xss).toBeUndefined();
  });

  it('names every meter and control for assistive technology', () => {
    renderDashboard(
      toDashboardModel(
        [
          account('claude:work-a', {}, [
            window(),
            window({ window_kind: 'weekly', scope: 'opus', used_percent: 62.4 }),
          ]),
        ],
        'provider',
        DEFAULT_FILTERS,
        NOW,
        UTC,
      ),
    );
    const fiveHour = screen.getByRole('meter', { name: '5-hour used' });
    expect(fiveHour.getAttribute('aria-valuenow')).toBe('40');
    expect(fiveHour.getAttribute('aria-valuetext')).toBe('40%');
    const weekly = screen.getByRole('meter', { name: 'Weekly · opus used' });
    expect(weekly.getAttribute('aria-valuetext')).toBe('62%');

    expect(screen.getByRole('button', { name: 'By provider' }).getAttribute('aria-pressed')).toBe(
      'true',
    );
    expect(
      screen.getByRole('button', { name: 'Soonest available' }).getAttribute('aria-pressed'),
    ).toBe('false');
    expect(screen.getByRole('combobox', { name: 'Provider' })).toBeTruthy();
    expect(screen.getByRole('combobox', { name: 'State' })).toBeTruthy();
    expect(screen.getByRole('region', { name: 'Claude subscription' })).toBeTruthy();
    expect(screen.getByRole('article', { name: 'work-a' })).toBeTruthy();
  });

  it('names the agent credential and the soft/hard state as the CLI does (AL4b)', () => {
    const accounts = [
      account('claude:work-a', {
        credentials: [
          { ...facts('device-a', NOW - MINUTE), credential_kind: 'long-lived-issued-token' },
        ],
        credential_summary: {
          agent_credential: { kind: 'setup_token', label: 'setup token', device_id: 'device-a' },
          soft: { present: true, expires_at_ms: NOW + 9 * 24 * HOUR, device_id: 'device-a' },
          hard: { factor_kinds: ['totp', 'passkey'], factor_count: 2 },
          plan_tier_source: null,
        },
      }),
      // Nothing observed yet, from a server that predates the summary.
      account(
        'claude:work-b',
        {
          availability: {
            state: 'unknown',
            available_at_ms: null,
            reason: 'no_source',
            stale: false,
          },
        },
        [],
      ),
    ];
    renderDashboard(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC));
    expect(screen.getByTestId('account-limits-agent-credential-claude-work-a').textContent).toBe(
      'Setup token',
    );
    expect(screen.getByTestId('account-limits-soft-hard-claude-work-a').textContent).toBe(
      'Soft: session 9d · Hard: TOTP + passkey',
    );
    expect(screen.queryByTestId('account-limits-credential-summary-claude-work-b')).toBeNull();
    expect(screen.getByTestId('account-limits-availability-claude-work-b').textContent).toBe(
      'No data yet',
    );
    expect(screen.getByTestId('account-limits-no-windows-claude-work-b')).toBeTruthy();
  });
});

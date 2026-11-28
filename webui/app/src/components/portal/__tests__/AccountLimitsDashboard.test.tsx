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
 * markup, and that the meters and controls carry their accessible names. For
 * the Refresh button (AL11b): it is the same element, keeps keyboard focus
 * while it is disabled and re-enabled, reports through a polite live region,
 * and calls back only when it may.
 * No mocks: the component is presentational and takes the model as a prop.
 * Every account name and device id is an invented fixture.
 */

import { createSignal } from 'solid-js';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';
import type {
  AccountCredentialFacts,
  AccountLatestBinding,
  AccountLimitWindow,
  AccountLimits,
} from '@agent-harbor/rest-client';

import { AccountLimitsDashboard } from '../AccountLimitsDashboard';
import {
  DEFAULT_FILTERS,
  applyDeviceStatus,
  applyRefreshFinished,
  applyView,
  applyWindowUpdated,
  refreshAccepted,
  refreshRefused,
  refreshRequested,
  stateFromList,
  toDashboardModel,
  toRefreshAllModel,
  type AccountLimitsState,
  type RefreshStates,
  type AccountLimitsSortMode,
  type DashboardModel,
} from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';

const SECOND = 1_000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;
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
    // AL28: the row's own bar is named and valued in words, and the
    // per-window meters are in the row's detail, behind its toggle.
    const rowBar = screen.getByRole('meter', { name: '5h used' });
    expect(rowBar.getAttribute('aria-valuenow')).toBe('40');
    expect(screen.queryByRole('meter', { name: '5-hour used' })).toBeNull();
    const toggle = screen.getByRole('button', { name: /work-a/ });
    expect(toggle.getAttribute('aria-expanded')).toBe('false');
    toggle.click();
    expect(toggle.getAttribute('aria-expanded')).toBe('true');

    const fiveHour = screen.getByRole('meter', { name: '5-hour used' });
    expect(fiveHour.getAttribute('aria-valuenow')).toBe('40');
    expect(fiveHour.getAttribute('aria-valuetext')).toBe('40%');
    const weekly = screen.getByRole('meter', { name: 'Weekly · opus used' });
    expect(weekly.getAttribute('aria-valuetext')).toBe('62%');

    // The order is one labelled control now (AL28), on the order shown.
    const sort = screen.getByRole('combobox', { name: 'Sort' }) as HTMLSelectElement;
    expect(sort.value).toBe('provider');
    expect([...sort.options].map(option => option.textContent)).toContain('Soonest available');
    expect(screen.getByRole('combobox', { name: 'Provider' })).toBeTruthy();
    expect(screen.getByRole('combobox', { name: 'State' })).toBeTruthy();
    expect(screen.getByRole('region', { name: 'Claude subscription' })).toBeTruthy();
    expect(screen.getByRole('rowgroup', { name: 'work-a' })).toBeTruthy();
    expect(screen.getByRole('columnheader', { name: '5h limit' })).toBeTruthy();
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

describe('AccountLimitsDashboard Refresh buttons (AL11b)', () => {
  const accounts = [
    account('claude:work-a'),
    account('opencode:work-a', { limit_provider: 'opencode', no_limit_source: true }, []),
  ];
  const modelAt = (states: RefreshStates, at = NOW) =>
    toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, at, { ...UTC, refreshStates: states });

  function renderWithRefresh(initial: DashboardModel) {
    const [model, setModel] = createSignal(initial);
    const refreshed: string[] = [];
    let refreshedAll = 0;
    render(() => (
      <AccountLimitsDashboard
        model={model()}
        sort="provider"
        onSortChange={() => {}}
        filters={DEFAULT_FILTERS}
        onFiltersChange={() => {}}
        live="live"
        onRefresh={accountId => refreshed.push(accountId)}
        onRefreshAll={() => {
          refreshedAll += 1;
        }}
        refreshAll={toRefreshAllModel({ phase: 'idle' }, {}, NOW)}
      />
    ));
    return { setModel, refreshed, refreshedAll: () => refreshedAll };
  }

  it('is named after its account, described by a live outcome line, and absent without a source', () => {
    renderWithRefresh(modelAt({}));
    // The button is in the row's detail (AL28).
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    const button = screen.getByRole('button', { name: 'Refresh limits of work-a (claude)' });
    const status = screen.getByTestId('account-limits-refresh-status-claude-work-a');
    expect(status.getAttribute('role')).toBe('status');
    expect(button.getAttribute('aria-describedby')).toBe(status.id);
    expect(status.textContent).toBe('');
    expect(screen.queryByTestId('account-limits-refresh-opencode-work-a')).toBeNull();
    expect(screen.getByRole('button', { name: 'Refresh all' })).toBeTruthy();
  });

  it('stays the same focused element through a refresh, and calls back only when enabled', () => {
    const { setModel, refreshed, refreshedAll } = renderWithRefresh(modelAt({}));
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    const button = screen.getByTestId('account-limits-refresh-claude-work-a');
    button.focus();
    button.click();
    expect(refreshed).toEqual(['claude:work-a']);

    // The route marks the account running: the button is aria-disabled and
    // busy, keeps focus, and a further press does nothing.
    let states = refreshRequested({}, 'claude:work-a', NOW);
    setModel(modelAt(states));
    expect(screen.getByTestId('account-limits-refresh-claude-work-a')).toBe(button);
    expect(button.getAttribute('aria-disabled')).toBe('true');
    expect(button.getAttribute('aria-busy')).toBe('true');
    expect(button.textContent).toBe('Refreshing…');
    expect(document.activeElement).toBe(button);
    button.click();
    expect(refreshed).toEqual(['claude:work-a']);

    // The outcome arrives: re-enabled, still focused, the line says how it went.
    states = applyRefreshFinished(states, {
      refresh_id: 'r-1',
      account_id: 'claude:work-a',
      outcome: 'ok',
      windows: 2,
      now_ms: NOW + SECOND,
    });
    setModel(modelAt(states, NOW + SECOND));
    expect(screen.getByTestId('account-limits-refresh-claude-work-a')).toBe(button);
    expect(button.hasAttribute('aria-disabled')).toBe(false);
    expect(document.activeElement).toBe(button);
    expect(screen.getByTestId('account-limits-refresh-status-claude-work-a').textContent).toBe(
      'Refreshed from the provider API (2 windows)',
    );

    // A 409 backoff holds it, with the time.
    states = refreshRefused(
      states,
      'claude:work-a',
      { reason: 'backoff', until_ms: NOW + 2 * HOUR + 32 * MINUTE },
      NOW + 2 * SECOND,
    );
    setModel(modelAt(states, NOW + 2 * SECOND));
    const line = screen.getByTestId('account-limits-refresh-status-claude-work-a');
    expect(line.textContent).toBe('Backing off until 14:32');
    expect(line.getAttribute('data-tone')).toBe('warning');
    button.click();
    expect(refreshed).toEqual(['claude:work-a']);

    screen.getByTestId('account-limits-refresh-all').click();
    expect(refreshedAll()).toBe(1);
  });
});

describe('AccountLimitsDashboard sync line (AL16)', () => {
  it('shows where the merged state comes from, and warns while the server is unreachable', () => {
    const accounts = [account('claude:work-a')];
    const setModel = renderDashboard(
      toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, {
        ...UTC,
        syncStatus: { state: 'connected', server: 'hub', last_sync_at_ms: NOW - 12 * SECOND },
      }),
    );
    const line = screen.getByTestId('account-limits-sync-status');
    expect(line.textContent).toBe('Merged from server hub, last sync 12s ago');
    expect(line.getAttribute('data-tone')).toBe('ok');
    setModel(
      toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, {
        ...UTC,
        syncStatus: { state: 'unreachable', server: 'hub', unreachable_since_ms: NOW - HOUR },
      }),
    );
    const down = screen.getByTestId('account-limits-sync-status');
    expect(down.textContent).toBe(
      "Server hub unreachable since 11:00 — showing this device's data",
    );
    expect(down.getAttribute('data-tone')).toBe('warning');
    setModel(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC));
    expect(screen.queryByTestId('account-limits-sync-status')).toBeNull();
  });
});

describe('AccountLimitsDashboard dense table (AL28)', () => {
  /** A 5-hour window `elapsed` into its 5 hours at NOW, `used` % used. */
  const fiveHour = (used: number, elapsedMs: number, overrides: Partial<AccountLimitWindow> = {}) =>
    window({ used_percent: used, reset_at_ms: NOW + 5 * HOUR - elapsedMs, ...overrides });
  const weekly = (used: number, overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      window_kind: 'weekly',
      used_percent: used,
      reset_at_ms: NOW + 5 * 24 * HOUR,
      window_seconds: 604_800,
      ...overrides,
    });
  const banked = (count: number, overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      window_kind: 'credits',
      scope: 'reset_credits',
      used_percent: null,
      limit_value: count,
      unit: 'resets',
      reset_at_ms: null,
      window_seconds: null,
      source: 'proxy_body',
      ...overrides,
    });
  const rowOrder = () =>
    [...document.querySelectorAll('[data-testid^="account-limits-card-"]')].map(row =>
      row.getAttribute('data-account-id'),
    );

  it('draws one row per account, with both bars, the marker at the elapsed share and the pace', () => {
    const accounts = [
      account('claude:work-a', {}, [fiveHour(20, 150 * MINUTE), weekly(40)]),
      account('claude:work-b', {}, [fiveHour(80, 150 * MINUTE)]),
      account('claude:work-c', {}, [fiveHour(97, HOUR, { status: 'limited', freshness: 'held' })]),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    expect(rowOrder()).toEqual(['claude:work-a', 'claude:work-b', 'claude:work-c']);
    expect(document.querySelectorAll('tbody[data-account-id]')).toHaveLength(3);

    // Midpoint of the 5-hour window: the marker at 50 %, a 20 % fill under it.
    const bar = screen.getByTestId('account-limits-5h-claude-work-a');
    expect(bar.getAttribute('data-pace')).toBe('under');
    expect(screen.getByTestId('account-limits-5h-claude-work-a-marker').style.left).toBe('50%');
    const fill = screen.getByTestId('account-limits-5h-claude-work-a-fill');
    expect(fill.style.width).toBe('20%');
    expect(fill.className).toContain('bg-status-success');
    // AL44: no percentage is printed beside the bar; the meter carries it.
    expect(screen.queryByTestId('account-limits-5h-claude-work-a-percent')).toBeNull();
    expect(
      screen.getByTestId('account-limits-5h-claude-work-a-meter').getAttribute('aria-valuenow'),
    ).toBe('20');
    // Two days into the weekly window, 40 % used: over ideal burn, amber.
    expect(
      screen.getByTestId('account-limits-weekly-claude-work-a').getAttribute('data-pace'),
    ).toBe('over');
    expect(screen.getByTestId('account-limits-weekly-claude-work-a-fill').className).toContain(
      'bg-status-warning',
    );
    // Over pace on the 5-hour bar.
    expect(screen.getByTestId('account-limits-5h-claude-work-b-fill').className).toContain(
      'bg-status-warning',
    );
    // Depleted: a full red bar, sorted last; no weekly window is a dash.
    expect(screen.getByTestId('account-limits-5h-claude-work-c-fill').style.width).toBe('100%');
    expect(screen.getByTestId('account-limits-5h-claude-work-c-fill').className).toContain(
      'bg-status-error',
    );
    expect(screen.getByTestId('account-limits-weekly-claude-work-c-none')).toBeTruthy();
    // The compact reset times, with the clock time on hover.
    const reset = screen.getByTestId('account-limits-reset-claude-work-a-rolling_5h');
    expect(reset.textContent).toBe('5h 2h30m');
    expect(reset.getAttribute('title')).toBe('5h resets at 14:30');
    expect(screen.getByTestId('account-limits-reset-claude-work-a-weekly').textContent).toBe(
      'wk 5d0h',
    );
  });

  it('lists weekly-depleted rows by weekly reset, before 5h-depleted ones, in both orders (AL45)', () => {
    const weeklyOut = (resetAt: number | null) =>
      weekly(100, { status: 'limited', reset_at_ms: resetAt });
    const accounts = [
      account('claude:a-late', {}, [fiveHour(10, HOUR), weeklyOut(NOW + 3 * DAY)]),
      account('claude:b-none', {}, [fiveHour(10, HOUR), weeklyOut(null)]),
      account('claude:c-five', {}, [fiveHour(100, HOUR, { status: 'limited' }), weekly(30)]),
      account('claude:d-soon', {}, [fiveHour(10, HOUR), weeklyOut(NOW + DAY)]),
      account('claude:e-fresh', {}, [fiveHour(50, HOUR), weekly(10)]),
      account('claude:f-used', {}, [fiveHour(5, HOUR), weekly(70)]),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    expect(rowOrder()).toEqual([
      'claude:f-used',
      'claude:e-fresh',
      'claude:d-soon',
      'claude:a-late',
      'claude:b-none',
      'claude:c-five',
    ]);
    cleanup();
    renderDashboard(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC), 'provider');
    expect(rowOrder()).toEqual([
      'claude:d-soon',
      'claude:a-late',
      'claude:b-none',
      'claude:c-five',
      'claude:e-fresh',
      'claude:f-used',
    ]);
  });

  it('keeps the bar and reset-time elements across the one-second rebuild, so the hover text stays', () => {
    // The route rebuilds the model every second. A cell element replaced on
    // each rebuild drops the browser's hover tooltip (the absolute reset
    // time) within a second of it appearing, so the cells must be updated in
    // place: the same elements, with the new countdown.
    const accounts = [account('claude:work-a', {}, [fiveHour(20, 150 * MINUTE), weekly(40)])];
    const setModel = renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    const reset = screen.getByTestId('account-limits-reset-claude-work-a-rolling_5h');
    const weeklyReset = screen.getByTestId('account-limits-reset-claude-work-a-weekly');
    const bar = screen.getByTestId('account-limits-5h-claude-work-a');
    expect(reset.textContent).toBe('5h 2h30m');

    setModel(toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW + MINUTE, UTC));
    expect(screen.getByTestId('account-limits-reset-claude-work-a-rolling_5h')).toBe(reset);
    expect(screen.getByTestId('account-limits-reset-claude-work-a-weekly')).toBe(weeklyReset);
    expect(screen.getByTestId('account-limits-5h-claude-work-a')).toBe(bar);
    expect(reset.textContent).toBe('5h 2h29m');
    expect(reset.getAttribute('title')).toBe('5h resets at 14:30');
  });

  it('opens one row at a time with Enter or Space, and closes it again', () => {
    const accounts = [account('claude:work-a'), account('claude:work-b')];
    renderDashboard(toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, UTC));
    const toggleA = screen.getByTestId('account-limits-toggle-claude-work-a');
    const toggleB = screen.getByTestId('account-limits-toggle-claude-work-b');
    const detailA = screen.getByTestId('account-limits-detail-claude-work-a');
    const detailB = screen.getByTestId('account-limits-detail-claude-work-b');
    expect(toggleA.tagName).toBe('BUTTON');
    expect(toggleA.getAttribute('aria-controls')).toBe(detailA.id);
    expect(detailA.hidden && detailB.hidden).toBe(true);

    toggleA.focus();
    fireEvent.keyDown(toggleA, { key: 'Enter' });
    expect(toggleA.getAttribute('aria-expanded')).toBe('true');
    expect(detailA.hidden).toBe(false);
    expect(document.activeElement).toBe(toggleA);

    // Space on the other row opens it and closes the first: one open at a time.
    fireEvent.keyDown(toggleB, { key: ' ' });
    expect(toggleB.getAttribute('aria-expanded')).toBe('true');
    expect(detailB.hidden).toBe(false);
    expect(toggleA.getAttribute('aria-expanded')).toBe('false');
    expect(detailA.hidden).toBe(true);

    // Enter again closes it; other keys do nothing.
    fireEvent.keyDown(toggleB, { key: 'Enter' });
    expect(detailB.hidden).toBe(true);
    fireEvent.keyDown(toggleB, { key: 'a' });
    expect(detailB.hidden).toBe(true);
    // A pointer click toggles too.
    toggleB.click();
    expect(detailB.hidden).toBe(false);
  });

  it('shows the bankable resets: a Codex count, 0, a Claude unconfirmed reading, and none', () => {
    const accounts = [
      account('codex:work-a', { limit_provider: 'openai-chatgpt' }, [
        fiveHour(10, HOUR),
        banked(3),
      ]),
      account('codex:work-b', { limit_provider: 'openai-chatgpt' }, [
        fiveHour(10, HOUR),
        banked(0),
      ]),
      account('claude:work-a', {}, [fiveHour(10, HOUR), banked(1, { label: 'five_hour' })]),
      account('copilot:work-a', { limit_provider: 'github-copilot' }, [
        window({ window_kind: 'monthly', reset_at_ms: NOW + 9 * 24 * HOUR }),
      ]),
    ];
    renderDashboard(toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, UTC));
    const cell = (id: string) => screen.getByTestId(`account-limits-bankable-${id}`);
    expect(cell('codex-work-a').textContent).toBe('3 banked');
    expect(cell('codex-work-a').getAttribute('data-confirmed')).toBe('true');
    // 0 is a reading, shown explicitly.
    expect(cell('codex-work-b').textContent).toBe('0 banked');
    expect(cell('codex-work-b').getAttribute('data-supported')).toBe('true');
    // Claude's mapping is unconfirmed (U): marked, and said for screen readers.
    expect(cell('claude-work-a').getAttribute('data-confirmed')).toBe('false');
    expect(cell('claude-work-a').textContent).toBe('1 available? (unconfirmed)');
    // A provider without the feature: a greyed dash.
    expect(cell('copilot-work-a').getAttribute('data-supported')).toBe('false');
    expect(cell('copilot-work-a').textContent).toBe('—');
    expect(cell('copilot-work-a').className).toContain('opacity-60');
  });

  it('shows a Claude or Codex account without a reading as not observed yet, not unsupported (R13)', () => {
    const accounts = [
      account('codex:work-a', { limit_provider: 'openai-chatgpt' }, [fiveHour(10, HOUR)]),
      account('claude:work-a', {}, [fiveHour(10, HOUR)]),
      account('copilot:work-a', { limit_provider: 'github-copilot' }, [
        window({ window_kind: 'monthly', reset_at_ms: NOW + 9 * 24 * HOUR }),
      ]),
    ];
    renderDashboard(toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, UTC));
    const cell = (id: string) => screen.getByTestId(`account-limits-bankable-${id}`);
    for (const id of ['codex-work-a', 'claude-work-a']) {
      expect(cell(id).textContent).toBe('—');
      expect(cell(id).getAttribute('data-supported')).toBe('true');
      expect(cell(id).getAttribute('data-observed')).toBe('false');
      expect(cell(id).getAttribute('title')).toBe('No reset count observed yet');
      expect(cell(id).className).not.toContain('opacity-60');
    }
    // The provider without the feature keeps its greyed dash and its title.
    expect(cell('copilot-work-a').getAttribute('data-supported')).toBe('false');
    expect(cell('copilot-work-a').getAttribute('data-observed')).toBeNull();
    expect(cell('copilot-work-a').getAttribute('title')).toBe(
      'This provider reports no reset count',
    );
  });

  it('re-sorts and updates a row in place when a live window_updated arrives', () => {
    const accounts = [
      account('claude:work-a', {}, [fiveHour(10, 150 * MINUTE)]),
      account('claude:work-b', {}, [fiveHour(30, 150 * MINUTE)]),
    ];
    let state = stateFromList({ now_ms: NOW, accounts }, NOW);
    const setModel = renderDashboard(
      toDashboardModel(state.accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    expect(rowOrder()).toEqual(['claude:work-a', 'claude:work-b']);
    const rowA = screen.getByTestId('account-limits-card-claude-work-a');
    screen.getByTestId('account-limits-toggle-claude-work-a').click();

    // The stream reports work-a's 5-hour window at 90 %: over pace, so it
    // moves below work-b, the same element, still open.
    const result = applyWindowUpdated(
      state,
      {
        account_id: 'claude:work-a',
        window: fiveHour(90, 150 * MINUTE, { observed_at_ms: NOW }),
        availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
        now_ms: NOW + SECOND,
      },
      NOW + SECOND,
    );
    expect(result.applied).toBe(true);
    state = result.state;
    setModel(
      toDashboardModel(state.accounts, 'underutilization', DEFAULT_FILTERS, NOW + SECOND, UTC),
    );
    expect(rowOrder()).toEqual(['claude:work-b', 'claude:work-a']);
    expect(screen.getByTestId('account-limits-card-claude-work-a')).toBe(rowA);
    expect(
      screen.getByTestId('account-limits-5h-claude-work-a-meter').getAttribute('aria-valuenow'),
    ).toBe('90');
    expect(screen.getByTestId('account-limits-5h-claude-work-a').getAttribute('data-pace')).toBe(
      'over',
    );
    expect(screen.getByTestId('account-limits-detail-claude-work-a').hidden).toBe(false);
  });

  it('opens the row a link points at, and marks the refresh in flight in the row', () => {
    const accounts = [
      account('claude:work-a', {
        refreshing: { started_at_ms: NOW - 12 * SECOND, trigger: 'stale' },
      }),
      account('claude:work-b'),
    ];
    render(() => (
      <AccountLimitsDashboard
        model={toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, UTC)}
        sort="alphabetical"
        onSortChange={() => {}}
        filters={DEFAULT_FILTERS}
        onFiltersChange={() => {}}
        live="live"
        focusAccountId="claude:work-b"
      />
    ));
    expect(screen.getByTestId('account-limits-detail-claude-work-b').hidden).toBe(false);
    expect(
      screen.getByTestId('account-limits-card-claude-work-b').getAttribute('data-focused'),
    ).toBe('true');
    const liveness = screen.getByTestId('account-limits-liveness-claude-work-a');
    expect(liveness.getAttribute('data-refreshing')).toBe('true');
    expect(liveness.textContent).toContain('Refreshing…');
    expect(screen.getByTestId('account-limits-liveness-claude-work-b').textContent).toBe(
      'fresh · 3m ago · proxy',
    );
  });

  it('selects an order through the sort control and the sortable headers', () => {
    const chosen: string[] = [];
    render(() => (
      <AccountLimitsDashboard
        model={toDashboardModel(
          [account('claude:work-a')],
          'underutilization',
          DEFAULT_FILTERS,
          NOW,
          UTC,
        )}
        sort="underutilization"
        onSortChange={sort => chosen.push(sort)}
        filters={DEFAULT_FILTERS}
        onFiltersChange={() => {}}
        live="live"
      />
    ));
    const select = screen.getByTestId('account-limits-sort') as HTMLSelectElement;
    expect(select.value).toBe('underutilization');
    fireEvent.change(select, { target: { value: 'nearest_reset' } });
    screen.getByTestId('account-limits-sort-column-alphabetical').click();
    expect(chosen).toEqual(['nearest_reset', 'alphabetical']);
    expect(screen.getByRole('columnheader', { name: '5h limit' }).getAttribute('aria-sort')).toBe(
      'ascending',
    );
  });
});

describe('AccountLimitsDashboard guidance (G3)', () => {
  const collector = (last_outcome: string) => ({
    collector: 'minimax.remains',
    last_outcome,
    last_success_at_ms: NOW - HOUR,
    next_due_at_ms: NOW + HOUR,
    backoff_until_ms: null,
  });

  afterEach(() => {
    try {
      globalThis.localStorage?.clear();
    } catch {
      // No storage in this environment: nothing to clear.
    }
  });

  it('renders the update CTA for drift, the re-auth CTA for a refused credential, and none for a known-good account', () => {
    const accounts = [
      account('opencode:drifted', {
        limit_provider: 'minimax',
        collectors: [collector('drift')],
      }),
      account('opencode:refused', {
        limit_provider: 'minimax',
        signed_in: 'invalid',
      }),
      account('claude:good'),
    ];
    renderDashboard(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC));

    const drift = screen.getByTestId('account-limits-guidance-opencode-drifted');
    expect(drift.getAttribute('data-kind')).toBe('update');
    expect(drift.textContent).toContain('Update Agent Harbor to keep these limits accurate');
    // The CTA augments the row: its readings are still drawn.
    expect(screen.getByTestId('account-limits-5h-opencode-drifted')).toBeTruthy();

    const reauth = screen.getByTestId('account-limits-guidance-opencode-refused');
    expect(reauth.getAttribute('data-kind')).toBe('reauth');
    expect(reauth.textContent).toContain('Re-authenticate refused');
    expect(screen.getByTestId('account-limits-guidance-command-opencode-refused').textContent).toBe(
      'ah accounts add minimax --label refused --replace',
    );

    expect(screen.queryByTestId('account-limits-guidance-claude-good')).toBeNull();
  });

  it('is dismissible', () => {
    const accounts = [
      account('opencode:drifted', { limit_provider: 'minimax', collectors: [collector('drift')] }),
    ];
    renderDashboard(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC));
    fireEvent.click(screen.getByTestId('account-limits-guidance-dismiss-opencode-drifted'));
    expect(screen.queryByTestId('account-limits-guidance-opencode-drifted')).toBeNull();
  });
});

describe('AccountLimitsDashboard subscription label (AL31)', () => {
  it('shows the plan as the subscription model reads it, an unknown tier marked', () => {
    const accounts = [
      account('grok:gmail', {
        limit_provider: 'xai',
        plan_tier: 'SuperGrok Heavy',
        subscription: { family: 'grok', tier: 'SuperGrok Heavy', raw_tier: 'SuperGrok Heavy' },
      }),
      account('opencode:mm', {
        limit_provider: 'minimax',
        plan_tier: 'Plus',
        subscription: { family: 'minimax', raw_tier: 'Plus' },
      }),
      account('claude:work', { plan_tier: 'max' }),
    ];
    renderDashboard(toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC));
    expect(screen.getByTestId('account-limits-subscription-grok-gmail').textContent).toContain(
      'Grok · SuperGrok Heavy',
    );
    const unknown = screen.getByTestId('account-limits-subscription-opencode-mm');
    expect(unknown.textContent).toContain('MiniMax · Plus (unrecognized)');
    expect(unknown.getAttribute('data-tier-unknown')).toBe('true');
    // Without a subscription view, the raw plan still shows.
    expect(screen.queryByTestId('account-limits-subscription-claude-work')).toBeNull();
    expect(screen.getByTestId('account-limits-row-claude-work').textContent).toContain('max');
  });
});

describe('AccountLimitsDashboard polish (AL44)', () => {
  const fiveHour = (used: number, resetInMs: number) =>
    window({ used_percent: used, reset_at_ms: NOW + resetInMs });

  it('shows a provider icon with an accessible name instead of the provider label', () => {
    const accounts = [
      account('claude:work-a'),
      account('codex:work-b', { limit_provider: 'openai-chatgpt' }),
      account('opencode:later', { limit_provider: 'acme-cloud' }),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, UTC),
      'alphabetical',
    );
    const icon = screen.getByTestId('account-limits-provider-icon-claude-work-a');
    expect(icon.getAttribute('role')).toBe('img');
    expect(icon.getAttribute('aria-label')).toBe('Claude subscription');
    expect(icon.getAttribute('title')).toBe('Claude subscription');
    expect(icon.textContent).toBe('Cl');
    expect(icon.getAttribute('data-known')).toBe('true');
    expect(screen.getByRole('img', { name: 'ChatGPT / Codex' }).textContent).toBe('CG');
    // The label is no longer printed in the row: the icon names it.
    expect(screen.getByTestId('account-limits-row-claude-work-a').textContent).not.toContain(
      'Claude subscription',
    );
    // A provider without a mark: a neutral badge, still named.
    const fallback = screen.getByTestId('account-limits-provider-icon-opencode-later');
    expect(fallback.getAttribute('data-known')).toBe('false');
    expect(fallback.getAttribute('aria-label')).toBe('acme-cloud');
    expect(fallback.className).toContain('bg-status-neutral');
  });

  it('heads the bankable column "Resets" and prints no percentage beside the bars', () => {
    renderDashboard(
      toDashboardModel(
        [
          account('claude:work-a', {}, [
            fiveHour(42, 2 * HOUR),
            window({
              window_kind: 'weekly',
              used_percent: 64,
              reset_at_ms: NOW + 3 * DAY,
              window_seconds: 604_800,
            }),
          ]),
        ],
        'underutilization',
        DEFAULT_FILTERS,
        NOW,
        UTC,
      ),
      'underutilization',
    );
    const header = screen.getByTestId('account-limits-resets-header');
    expect(header.textContent).toBe('Resets');
    const headers = [...document.querySelectorAll('thead th')].map(th => th.textContent ?? '');
    expect(headers.join('|')).not.toMatch(/Bankable/);
    const row = screen.getByTestId('account-limits-row-claude-work-a');
    expect(row.textContent).not.toMatch(/\d+%/);
    for (const [testId, value] of [
      ['account-limits-5h-claude-work-a-meter', '42'],
      ['account-limits-weekly-claude-work-a-meter', '64'],
    ] as const) {
      const meter = screen.getByTestId(testId);
      expect(meter.getAttribute('role')).toBe('meter');
      expect(meter.getAttribute('aria-valuenow')).toBe(value);
      expect(meter.getAttribute('aria-valuetext')).toContain(`${value}% used`);
    }
    // The detail still prints the share.
    screen.getByTestId('account-limits-toggle-claude-work-a').click();
    expect(screen.getByTestId('limit-window-claude-work-a-rolling_5h--percent').textContent).toBe(
      '42%',
    );
  });

  it('shows the ETA to each limit under its bar, with the friendly time on hover', () => {
    renderDashboard(
      toDashboardModel(
        [
          // One hour into the 5-hour window at 50 %: the limit in an hour.
          account('claude:work-a', {}, [
            fiveHour(50, 4 * HOUR),
            window({
              window_kind: 'weekly',
              used_percent: 10,
              reset_at_ms: NOW + 5 * DAY,
              window_seconds: 604_800,
            }),
          ]),
          account('claude:work-b', {}, [
            fiveHour(100, HOUR),
            window({
              window_kind: 'weekly',
              used_percent: 0,
              reset_at_ms: NOW + 5 * DAY,
              window_seconds: 604_800,
            }),
          ]),
        ],
        'alphabetical',
        DEFAULT_FILTERS,
        NOW,
        UTC,
      ),
      'alphabetical',
    );
    const eta = (testId: string) => screen.getByTestId(testId);
    expect(eta('account-limits-5h-claude-work-a-eta').textContent).toBe('limit in ~1h00m');
    expect(eta('account-limits-5h-claude-work-a-eta').getAttribute('data-state')).toBe(
      'exhausts_at',
    );
    expect(eta('account-limits-5h-claude-work-a-eta').getAttribute('title')).toBe(
      'At this rate the 5h limit is reached at 13:00, before it resets at 16:00',
    );
    expect(eta('account-limits-5h-claude-work-a-eta').className).toContain('text-status-warning');
    expect(eta('account-limits-weekly-claude-work-a-eta').textContent).toBe('ok until reset');
    expect(eta('account-limits-5h-claude-work-b-eta').textContent).toBe('limited');
    expect(eta('account-limits-weekly-claude-work-b-eta').textContent).toBe('idle');
  });

  it("shows Refresh all's per-row outcome in the Data cell: queued, and why not refreshed", () => {
    const accounts = [account('claude:work-a'), account('claude:work-b'), account('claude:work-c')];
    const states = refreshAccepted(
      {},
      {
        refresh_id: 'all-1',
        accounts: ['claude:work-a'],
        skipped: [
          { account_id: 'claude:work-b', reason: 'no_collector' },
          { account_id: 'claude:work-c', reason: 'host_cap', until_ms: NOW + MINUTE },
        ],
      },
      NOW,
    );
    const setModel = renderDashboard(
      toDashboardModel(accounts, 'alphabetical', DEFAULT_FILTERS, NOW, {
        ...UTC,
        refreshStates: states,
      }),
      'alphabetical',
    );
    const queued = screen.getByTestId('account-limits-row-refresh-claude-work-a');
    expect(queued.textContent).toBe('queued');
    const skipped = screen.getByTestId('account-limits-row-refresh-claude-work-b');
    expect(skipped.textContent).toBe('Not refreshed: no refresh path');
    expect(skipped.getAttribute('title')).toBe(
      'Not refreshed: No refresh source yet for this account',
    );
    expect(screen.getByTestId('account-limits-row-refresh-claude-work-c').textContent).toContain(
      'rate-capped until 12:01',
    );
    // A new reading of work-b clears its note; the wait of work-c ends.
    const reread = [
      accounts[0]!,
      account('claude:work-b', {}, [window({ observed_at_ms: NOW + SECOND })]),
      accounts[2]!,
    ];
    setModel(
      toDashboardModel(reread, 'alphabetical', DEFAULT_FILTERS, NOW + 2 * MINUTE, {
        ...UTC,
        refreshStates: states,
      }),
    );
    expect(screen.queryByTestId('account-limits-row-refresh-claude-work-b')).toBeNull();
    expect(screen.queryByTestId('account-limits-row-refresh-claude-work-c')).toBeNull();
  });

  it('colors a stale reading in the Data cell, so it stands out', () => {
    renderDashboard(
      toDashboardModel(
        [
          account('claude:work-a', {}, [
            window({ freshness: 'stale', observed_at_ms: NOW - 3 * HOUR }),
          ]),
        ],
        'alphabetical',
        DEFAULT_FILTERS,
        NOW,
        UTC,
      ),
      'alphabetical',
    );
    const liveness = screen.getByTestId('account-limits-liveness-claude-work-a');
    expect(liveness.getAttribute('data-freshness')).toBe('stale');
    const word = [...liveness.querySelectorAll('span')].find(span => span.textContent === 'stale');
    expect(word?.className).toContain('text-status-warning');
    expect(liveness.querySelector('[title]')?.getAttribute('title')).toBe(
      'Newest reading 09:00 via proxy',
    );
  });
});

describe('AccountLimitsDashboard view banner (AL41)', () => {
  /** The model of `state` as the route builds it: its view, live. */
  const modelOf = (state: AccountLimitsState): DashboardModel =>
    toDashboardModel(state.accounts, 'alphabetical', DEFAULT_FILTERS, NOW, {
      ...UTC,
      ...(state.view ? { view: state.view } : {}),
      ...(state.syncStatus ? { syncStatus: state.syncStatus } : {}),
      live: 'live',
    });

  it("shows the hub's view as a line, the fallback as a status banner in its place, and the hub again", () => {
    let state = stateFromList(
      {
        now_ms: NOW,
        accounts: [account('claude:work-a'), account('claude:work-b')],
        view: { origin: 'hub', hub: 'hub-a', as_of_ms: NOW },
        sync_status: { state: 'connected', server: 'hub-a', last_sync_at_ms: NOW - SECOND },
      },
      NOW,
    );
    const setModel = renderDashboard(modelOf(state), 'alphabetical');
    const region = screen.getByTestId('account-limits-view');
    expect(region.getAttribute('role')).toBe('status');
    expect(region.getAttribute('data-banner')).toBe('false');
    expect(region.getAttribute('data-origin')).toBe('hub');
    expect(region.textContent).toBe('Fleet view from hub hub-a · live');
    // A connected device's push says nothing more.
    expect(screen.queryByTestId('account-limits-sync-status')).toBeNull();

    // The stream's `view`: the hub was lost.
    state = applyView(state, {
      origin: 'local_fallback',
      hub: 'hub-a',
      as_of_ms: NOW - 2 * HOUR,
      hub_unreachable_since_ms: NOW - HOUR,
      reason: 'unreachable',
      scope: 'fleet',
    });
    setModel(modelOf(state));
    const banner = screen.getByTestId('account-limits-view');
    // The same status region, replaced in place, so the switch is announced.
    expect(banner).toBe(region);
    expect(banner.getAttribute('role')).toBe('status');
    expect(banner.getAttribute('data-banner')).toBe('true');
    expect(banner.getAttribute('data-tone')).toBe('warning');
    expect(screen.getByTestId('account-limits-view-text').textContent).toBe(
      "Hub hub-a unreachable since 11:00; showing this device's local copy as of 10:00",
    );
    expect(banner.textContent).not.toMatch(/fleet view from/i);
    // A warning glyph beside the words, hidden from assistive technology.
    expect(banner.querySelector('[aria-hidden="true"]')?.textContent?.trim()).toBe('⚠');

    // And back: the hub answers again.
    state = applyView(state, { origin: 'hub', hub: 'hub-a', as_of_ms: NOW });
    setModel(modelOf(state));
    expect(screen.getByTestId('account-limits-view')).toBe(region);
    expect(region.getAttribute('data-banner')).toBe('false');
    expect(region.querySelector('[aria-hidden="true"]')).toBeNull();
    expect(region.textContent).toBe('Fleet view from hub hub-a · live');
  });

  it("marks another device's refresh from device_status_updated", () => {
    let state = stateFromList(
      {
        now_ms: NOW,
        accounts: [account('claude:work-a')],
        view: { origin: 'hub', hub: 'hub-a', as_of_ms: NOW },
      },
      NOW,
    );
    const setModel = renderDashboard(modelOf(state), 'alphabetical');
    expect(
      screen.getByTestId('account-limits-liveness-claude-work-a').getAttribute('data-refreshing'),
    ).toBeNull();

    const reread = account('claude:work-a', {
      refreshing: { started_at_ms: NOW - 12 * SECOND, trigger: 'stale', device_id: 'device-b' },
      last_refresh: {
        finished_at_ms: NOW - 2 * MINUTE,
        trigger: 'scheduled',
        served_by: 'anthropic.oauth_usage',
        source: 'provider_api',
        outcome: 'ok',
        windows: 2,
        fell_back: false,
        attempts: [
          {
            collector: 'anthropic.oauth_usage',
            source: 'provider_api',
            outcome: 'ok',
            called: true,
          },
        ],
        device_id: 'device-b',
      },
    });
    const result = applyDeviceStatus(
      state,
      { device_id: 'device-b', accounts: ['claude:work-a'], now_ms: NOW },
      [reread],
      NOW,
    );
    expect(result.applied).toBe(true);
    state = result.state;
    setModel(modelOf(state));
    expect(
      screen.getByTestId('account-limits-liveness-claude-work-a').getAttribute('data-refreshing'),
    ).toBe('true');
    expect(screen.getByTestId('account-limits-refreshing-claude-work-a').textContent).toBe(
      'Refreshing… on device-b (started 12s ago)',
    );
    expect(screen.getByTestId('account-limits-last-refresh-claude-work-a').textContent).toBe(
      'Last refresh 2m ago on device-b via provider API',
    );
  });

  it("keeps the AL16 line under the hub's view only while this device's readings do not reach it", () => {
    const state = stateFromList(
      {
        now_ms: NOW,
        accounts: [account('claude:work-a')],
        view: { origin: 'hub', hub: 'hub-a', as_of_ms: NOW },
        sync_status: {
          state: 'unreachable',
          server: 'hub-a',
          unreachable_since_ms: NOW - HOUR,
          reason: 'unreachable',
        },
      },
      NOW,
    );
    renderDashboard(modelOf(state), 'alphabetical');
    expect(screen.getByTestId('account-limits-view').getAttribute('data-banner')).toBe('false');
    const push = screen.getByTestId('account-limits-sync-status');
    expect(push.textContent).toBe("This device's readings have not reached hub hub-a since 11:00");
    expect(push.getAttribute('data-tone')).toBe('warning');
  });
});

describe('AccountLimitsDashboard accounts with no 5-hour limit (AL48)', () => {
  const weekly = (used: number) =>
    window({
      window_kind: 'weekly',
      used_percent: used,
      reset_at_ms: NOW + 5 * DAY,
      window_seconds: 604_800,
    });
  const NO_CAP_NAME = 'No 5-hour limit: verified account; the weekly limit is the only one';

  it('draws "No 5h cap" in the 5h cell, with no bar, marker, share or ETA, and the plan and evidence', () => {
    const accounts = [
      // A hub that predates AL48 still sends the superseded 5-hour row.
      account(
        'claude:verified',
        {
          plan_tier: 'max_20x',
          plan: { tier: 'ultra', label: 'Ultra', raw_tier: 'max_20x' },
          five_hour_limit: {
            state: 'absent',
            verified: true,
            evidence: {
              signal: 'usage_api',
              verdict: 'absent',
              source: 'provider_api',
              observed_at_ms: NOW - 12 * MINUTE,
              device_id: 'device-a',
            },
          },
        },
        [window({ used_percent: 90, reset_at_ms: NOW + HOUR }), weekly(10)],
      ),
      account('claude:capped', { plan_tier: 'pro' }, [window({ used_percent: 30 }), weekly(10)]),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    const cap = screen.getByTestId('account-limits-5h-claude-verified-no-cap');
    expect(cap.textContent).toBe('No 5h cap');
    expect(cap.getAttribute('aria-label')).toBe(NO_CAP_NAME);
    expect(cap.getAttribute('title')).toBe(NO_CAP_NAME);
    expect(screen.getByRole('img', { name: NO_CAP_NAME })).toBe(cap);
    const cell = cap.closest('td')!;
    expect(cell.querySelector('[role="meter"], [role="progressbar"], meter, progress')).toBeNull();
    expect(cell.textContent).not.toMatch(/\d+%|limit in|ok until reset|idle|limited/);
    expect(screen.queryByTestId('account-limits-5h-claude-verified')).toBeNull();
    expect(screen.queryByTestId('account-limits-5h-claude-verified-eta')).toBeNull();
    expect(screen.queryByTestId('account-limits-5h-claude-verified-marker')).toBeNull();
    // The weekly bar is drawn as before; the Resets-in cell's 5-hour side is a dash.
    expect(screen.getByTestId('account-limits-weekly-claude-verified-meter')).toBeTruthy();
    expect(screen.queryByTestId('account-limits-reset-claude-verified-rolling_5h')).toBeNull();
    const resetDash = screen.getByTestId('account-limits-reset-claude-verified-rolling_5h-no-cap');
    // No countdown to the superseded row's reset: the dash and its name only.
    expect(resetDash.textContent).toBe(`5h —${NO_CAP_NAME}`);
    // The capped account keeps its 5-hour bar.
    expect(screen.getByTestId('account-limits-5h-claude-capped-meter')).toBeTruthy();
    expect(screen.queryByTestId('account-limits-5h-claude-capped-no-cap')).toBeNull();
    // The plan line by its renamed tier; the raw one without a served plan.
    expect(screen.getByTestId('account-limits-plan-claude-verified').textContent).toBe(
      'Claude · Ultra',
    );
    expect(screen.queryByTestId('account-limits-plan-claude-capped')).toBeNull();
    expect(screen.getByTestId('account-limits-row-claude-capped').textContent).toContain('pro');
    // The detail: the verdict with its evidence, the weekly pace, and no 5h meter.
    screen.getByTestId('account-limits-toggle-claude-verified').click();
    expect(screen.getByTestId('account-limits-five-hour-limit-claude-verified').textContent).toBe(
      'Verified: no 5-hour limit (usage API, 12m ago)',
    );
    expect(screen.getByTestId('account-limits-pacing-claude-verified').textContent).toMatch(
      /^Pace: \d+\.\d{2}× ideal pace \(weekly\)$/,
    );
    expect(screen.queryByTestId('limit-window-claude-verified-rolling_5h--percent')).toBeNull();
  });

  it('draws the 5-hour bar as before when the signals disagree, and says so in the detail', () => {
    const accounts = [
      account(
        'claude:disagree',
        { five_hour_limit: { state: 'unknown', reason: 'signals_disagree', verified: null } },
        [window({ used_percent: 30 }), weekly(10)],
      ),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    expect(screen.getByTestId('account-limits-5h-claude-disagree-meter')).toBeTruthy();
    expect(screen.queryByTestId('account-limits-5h-claude-disagree-no-cap')).toBeNull();
    screen.getByTestId('account-limits-toggle-claude-disagree').click();
    expect(screen.getByTestId('account-limits-five-hour-limit-claude-disagree').textContent).toBe(
      '5-hour limit: signals disagree',
    );
    expect(screen.getByTestId('account-limits-pacing-claude-disagree').textContent).toMatch(
      /^5h pace: /,
    );
  });
});

describe('AccountLimitsDashboard rolled-over cell (AL51)', () => {
  const ROLLED_NAME = '5h limit reset at 11:05; not read since';

  it('draws a rolled-over window as its reset time: no meter, no dashed track, no ETA', () => {
    const accounts = [
      // The 5-hour window reset at 11:05 and was last read at 09:30 (85 % then).
      account(
        'claude:rolled',
        {
          availability: {
            state: 'at',
            available_at_ms: NOW - 55 * MINUTE,
            reason: null,
            stale: false,
          },
        },
        [
          window({
            used_percent: 85,
            status: 'warning',
            used: 42.5,
            limit_value: 50,
            unit: 'messages',
            reset_at_ms: NOW - 55 * MINUTE,
            observed_at_ms: NOW - 150 * MINUTE,
          }),
          window({
            window_kind: 'weekly',
            used_percent: 40,
            reset_at_ms: NOW + 3 * DAY,
            window_seconds: 604_800,
          }),
        ],
      ),
      account('claude:fresh', {}, [window({ used_percent: 30, reset_at_ms: NOW + 2 * HOUR })]),
    ];
    renderDashboard(
      toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    const reset = screen.getByTestId('account-limits-5h-claude-rolled-reset');
    expect(reset.textContent).toBe('reset at 11:05');
    expect(reset.getAttribute('aria-label')).toBe(ROLLED_NAME);
    expect(reset.getAttribute('title')).toBe(ROLLED_NAME);
    expect(screen.getByRole('img', { name: ROLLED_NAME })).toBe(reset);
    const cell = reset.closest('td')!;
    expect(cell.querySelector('[role="meter"], [role="progressbar"], meter, progress')).toBeNull();
    expect(cell.querySelector('[class*="dashed"]')).toBeNull();
    expect(cell.textContent).not.toMatch(/\d+%|presumed|limit in|ok until reset|idle|limited/);
    expect(screen.queryByTestId('account-limits-5h-claude-rolled')).toBeNull();
    expect(screen.queryByTestId('account-limits-5h-claude-rolled-eta')).toBeNull();
    expect(screen.queryByTestId('account-limits-5h-claude-rolled-marker')).toBeNull();
    // The weekly bar beside it, and the fresh account's 5-hour bar, are drawn as before.
    expect(screen.getByTestId('account-limits-weekly-claude-rolled-meter')).toBeTruthy();
    expect(screen.getByTestId('account-limits-5h-claude-fresh-meter')).toBeTruthy();
    expect(screen.getByTestId('account-limits-5h-claude-fresh-eta').textContent).not.toBe('');
    expect(screen.queryByTestId('account-limits-5h-claude-fresh-reset')).toBeNull();
    // The account is still available now, and first in the 5h underutilization order.
    const rows = screen
      .getAllByTestId(/^account-limits-row-claude-/)
      .map(row => row.dataset['testid']);
    expect(rows).toEqual(['account-limits-row-claude-rolled', 'account-limits-row-claude-fresh']);
    // The detail: the reset line, with no share, no count and no meter.
    screen.getByTestId('account-limits-toggle-claude-rolled').click();
    expect(screen.getByTestId('account-limits-availability-claude-rolled').textContent).toBe(
      'Available now',
    );
    const meter = screen.getByTestId('limit-window-claude-rolled-rolling_5h-');
    expect(meter.dataset['freshness']).toBe('rolled_over');
    expect(screen.getByTestId('limit-window-claude-rolled-rolling_5h--reset').textContent).toBe(
      'reset 11:05 — not observed since',
    );
    expect(meter.querySelector('[role="meter"]')).toBeNull();
    expect(meter.querySelector('[class*="dashed"]')).toBeNull();
    expect(screen.queryByTestId('limit-window-claude-rolled-rolling_5h--percent')).toBeNull();
    expect(meter.textContent).not.toMatch(/\d+%|presumed|42\.5/);
    expect(screen.getByTestId('limit-window-claude-rolled-weekly--percent').textContent).toBe(
      '40%',
    );
  });
});

describe('AccountLimitsDashboard expiry lines (MAS-AREQ7)', () => {
  const weeklyWindow = (overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      window_kind: 'weekly',
      used_percent: 30,
      reset_at_ms: NOW + 3 * DAY + 12 * HOUR,
      window_seconds: 604_800,
      ...overrides,
    });

  it('shows the weekly reset and the unspent share, never the 5-hour reset', () => {
    // The 5-hour window resets in ten minutes: it must not be read as the weekly reset.
    const worked = account('claude:worked', {}, [window({ used_percent: 90 }), weeklyWindow()]);
    const nearly = account('claude:nearly', {}, [
      weeklyWindow({ used_percent: 95, reset_at_ms: NOW + 20 * HOUR }),
    ]);
    const unreported = account('claude:unreported', {}, [window()]);
    renderDashboard(
      toDashboardModel([worked, nearly, unreported], 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );

    screen.getByTestId('account-limits-toggle-claude-worked').click();
    expect(
      screen.getByTestId('account-limits-expiry-claude-worked').getAttribute('data-bucket'),
    ).toBe('2-4');
    expect(screen.getByTestId('account-limits-expiry-weekly-claude-worked').textContent).toMatch(
      /^Weekly reset .+ \(in 3d 12h\), 70% unspent$/,
    );

    screen.getByTestId('account-limits-toggle-claude-nearly').click();
    expect(
      screen.getByTestId('account-limits-expiry-claude-nearly').getAttribute('data-bucket'),
    ).toBe('0-1');
    expect(screen.getByTestId('account-limits-expiry-weekly-claude-nearly').textContent).toMatch(
      /\(in 20h 0m\), 5% unspent$/,
    );

    // No weekly window: nothing is invented.
    screen.getByTestId('account-limits-toggle-claude-unreported').click();
    expect(screen.getByTestId('account-limits-expiry-weekly-claude-unreported').textContent).toBe(
      'Weekly reset unknown, unspent share unknown',
    );
  });
});

describe('AccountLimitsDashboard latest binding (EWS10)', () => {
  const weeklyWindow = window({
    window_kind: 'weekly',
    used_percent: 30,
    reset_at_ms: NOW + 3 * DAY + 12 * HOUR,
    window_seconds: 604_800,
  });
  // Contract-typed fixtures: what a hub that carries `latest_binding` serves.
  const decided: AccountLatestBinding = {
    reason: 'policy',
    reset_ordering_decided: true,
    at_ms: NOW - 5 * MINUTE,
  };
  const notDecided: AccountLatestBinding = {
    reason: 'load_fallback',
    reset_ordering_decided: false,
    at_ms: NOW - 2 * MINUTE,
  };

  it('test_webui_shows_the_ordering_decision_beside_the_weekly_reset', () => {
    const fixtures = [
      account('claude:account-a', { latest_binding: decided }, [weeklyWindow]),
      account('claude:account-b', { latest_binding: notDecided }, [weeklyWindow]),
      // Absent: a hub that predates EWS10, or an account never bound through a proxy.
      account('claude:account-c', {}, [weeklyWindow]),
    ];
    // Vacuity guard: one fixture per case (true, false, absent) in this run.
    expect(fixtures.map(fixture => fixture.latest_binding?.reset_ordering_decided)).toEqual([
      true,
      false,
      undefined,
    ]);
    renderDashboard(
      toDashboardModel(fixtures, 'underutilization', DEFAULT_FILTERS, NOW, UTC),
      'underutilization',
    );
    for (const id of ['account-a', 'account-b', 'account-c']) {
      screen.getByTestId(`account-limits-toggle-claude-${id}`).click();
      expect(screen.getByTestId(`account-limits-expiry-weekly-claude-${id}`).textContent).toMatch(
        /^Weekly reset .+ \(in 3d 12h\), 70% unspent$/,
      );
    }

    // true: "ordering decided this binding" and the reason, in the expiry cell beside the weekly line.
    const expiryA = screen.getByTestId('account-limits-expiry-claude-account-a');
    const bindingA = screen.getByTestId('account-limits-binding-claude-account-a');
    expect(expiryA.contains(bindingA)).toBe(true);
    expect(bindingA.previousElementSibling).toBe(
      screen.getByTestId('account-limits-expiry-weekly-claude-account-a'),
    );
    expect(bindingA.getAttribute('data-ordering-decided')).toBe('true');
    expect(screen.getByTestId('account-limits-binding-ordering-claude-account-a').textContent).toBe(
      'ordering decided this binding',
    );
    expect(screen.getByTestId('account-limits-binding-reason-claude-account-a').textContent).toBe(
      'reason: policy',
    );
    expect(bindingA.textContent).toBe('ordering decided this binding, reason: policy');

    // false: the reason alone, never the ordering words.
    const bindingB = screen.getByTestId('account-limits-binding-claude-account-b');
    expect(screen.getByTestId('account-limits-expiry-claude-account-b').contains(bindingB)).toBe(
      true,
    );
    expect(bindingB.getAttribute('data-ordering-decided')).toBe('false');
    expect(screen.queryByTestId('account-limits-binding-ordering-claude-account-b')).toBeNull();
    expect(bindingB.textContent).toBe('reason: load fallback');
    expect(bindingB.textContent).not.toMatch(/ordering decided/);

    // absent: nothing at all, the weekly line unchanged.
    expect(screen.queryByTestId('account-limits-binding-claude-account-c')).toBeNull();
    const expiryC = screen.getByTestId('account-limits-expiry-claude-account-c');
    expect(expiryC.textContent).not.toMatch(/ordering decided|reason/);
    expect(expiryC.children.length).toBe(1);
  });
});

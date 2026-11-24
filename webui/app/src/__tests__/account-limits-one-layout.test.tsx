/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account-Limits-Dashboard, AL44 addendum (2026-11-02): **one adaptive
 * layout** (spec § WebUI dashboard, "One adaptive layout"). The operator's
 * principle: there is one layout, the AL44 dense table, and it adapts to
 * the data available (hub or local, fresh, stale or missing); there is no
 * old layout beside a new one. These tests render the page in every data
 * state the spec lists and assert the same structure every time: the
 * toolbar, the view line region, the same six column headers in the same
 * order, a provider icon badge per row, the "Resets" column, no percentage
 * printed in a row, an ETA or its placeholder under each bar, friendly
 * times and no raw timestamp. Only the banner or line, the cells and the
 * table body's placeholder may differ between states, and each state's
 * expected one is asserted too.
 *
 * Two levels:
 * - the real route (`routes/portal/account-limits.tsx`) with the real view
 *   model, component and REST client in jsdom, for the states that come
 *   from the daemon's answer (or its absence: loading, an unreadable list);
 * - the component alone over models built by the real view model, for the
 *   states the page produces from them (every account filtered out) and
 *   for the viewport independence of the DOM.
 *
 * Mock justification (as in `account-limits-page.test.tsx`): `fetch` is a
 * fake answering `GET /api/v1/account-limits` with a scripted list, a 503,
 * or never (the loading state cannot be held open against a real server
 * on cue), and `EventSource`, which jsdom does not implement, is a fake
 * that stays silent, so the list answer is what the page shows. Every
 * fixture is contract-typed (`@agent-harbor/rest-client`) and invented;
 * the "older server" fixtures are the same type with the optional fields
 * a server before AL28/AL44 does not send left out.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  AccountLimitWindow,
  AccountLimits,
  AccountLimitsList,
  AccountLimitsView,
} from '@agent-harbor/rest-client';

import { AccountLimitsDashboard } from '../components/portal';
import PortalAccountLimitsPage from '../routes/portal/account-limits';
import {
  DEFAULT_FILTERS,
  toDashboardModel,
  tablePlaceholder,
  toPendingDashboardModel,
  type DashboardModel,
  type TablePlaceholderKind,
} from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';

const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/** The dense table's column headers, in order, in every state. */
const HEADERS = ['Account', '5h limit', 'Weekly limit', 'Resets in', 'Resets', 'Data'];

/** The 5h cell's name for an account with no 5-hour limit (AL48). */
const NO_CAP_NAME = 'No 5-hour limit: verified account; the weekly limit is the only one';

// =============================================================================
// Contract-typed fixtures (invented)
// =============================================================================

function window(now: number, overrides: Partial<AccountLimitWindow> = {}): AccountLimitWindow {
  return {
    window_kind: 'rolling_5h',
    scope: '',
    label: null,
    used_percent: 40,
    used: null,
    limit_value: null,
    unit: null,
    status: 'ok',
    reset_at_ms: now + 2 * HOUR,
    window_seconds: 18_000,
    observed_at_ms: now - 2 * MINUTE,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'device-one-layout-invented',
    ...overrides,
  };
}

function weekly(now: number, overrides: Partial<AccountLimitWindow> = {}): AccountLimitWindow {
  return window(now, {
    window_kind: 'weekly',
    used_percent: 55,
    reset_at_ms: now + 3 * DAY,
    window_seconds: 604_800,
    ...overrides,
  });
}

/**
 * An account as a current server sends it: AL28's `pacing` and
 * `created_at_ms`, AL44's `limit_eta`.
 */
function currentAccount(
  now: number,
  id: string,
  windows: AccountLimitWindow[],
  overrides: Partial<AccountLimits> = {},
): AccountLimits {
  const [agent, name] = id.split(':') as [string, string];
  return {
    account_id: id,
    agent,
    name,
    limit_provider: agent === 'codex' ? 'openai-chatgpt' : 'anthropic',
    plan_tier: 'max',
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows,
    credentials: [],
    collectors: [],
    no_limit_source: false,
    pacing: {
      state: 'paced',
      score: 0.8,
      used_fraction: 0.4,
      expected_fraction: 0.5,
      depleted_window: null,
      nearest_reset_at_ms: now + 2 * HOUR,
    },
    limit_eta: {
      rolling_5h: { state: 'not_before_reset', at_ms: null },
      weekly: { state: 'not_before_reset', at_ms: null },
    },
    created_at_ms: now - 30 * DAY,
    ...overrides,
  };
}

/**
 * An account as a server before AL28 and AL44 sends it: no `pacing`, no
 * `limit_eta`, no `created_at_ms` (nor AL4b's `credential_summary`, AL27's
 * `reset_credits` or AL31's `subscription`). Its weekly window states no
 * share and no length, so its ETA is `unknown` and the ETA line's
 * placeholder is drawn.
 */
function olderServerAccount(now: number, id: string): AccountLimits {
  const [agent, name] = id.split(':') as [string, string];
  return {
    account_id: id,
    agent,
    name,
    limit_provider: 'anthropic',
    plan_tier: null,
    signed_in: 'signed_in',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    windows: [window(now), weekly(now, { used_percent: null, window_seconds: null })],
    credentials: [],
    collectors: [],
    no_limit_source: false,
  };
}

/** Fresh, stale and rolled-over readings side by side, and an account with no reading yet. */
function mixedAccounts(now: number): AccountLimits[] {
  return [
    currentAccount(now, 'claude:fresh-a', [window(now), weekly(now)]),
    currentAccount(
      now,
      'claude:stale-b',
      [
        window(now, { observed_at_ms: now - 5 * HOUR, freshness: 'stale' }),
        weekly(now, { observed_at_ms: now - 5 * HOUR, freshness: 'stale' }),
      ],
      { availability: { state: 'now', available_at_ms: null, reason: null, stale: true } },
    ),
    // Open Question 23's subject, decided (Option B) and changed by AL51: a
    // rolled-over window's cell is its reset time, in the same row.
    currentAccount(now, 'claude:rolled-c', [
      window(now, {
        used_percent: 80,
        reset_at_ms: now - 20 * MINUTE,
        observed_at_ms: now - 4 * HOUR,
        freshness: 'rolled_over',
      }),
      weekly(now),
    ]),
    currentAccount(now, 'codex:unread-d', [], {
      availability: { state: 'unknown', available_at_ms: null, reason: 'no_data', stale: false },
    }),
  ];
}

/**
 * AL48: a verified account with no 5-hour limit as a current server sends it
 * (no 5-hour row, the weekly pacing basis, the plan), one whose superseded
 * 5-hour row is still in its windows, and a capped account beside them.
 */
function noFiveHourLimitAccounts(now: number): AccountLimits[] {
  const absent = {
    five_hour_limit: {
      state: 'absent',
      verified: true,
      evidence: {
        signal: 'usage_api',
        verdict: 'absent',
        source: 'provider_api',
        observed_at_ms: now - 10 * MINUTE,
        device_id: 'device-one-layout-invented',
      },
    },
    plan_tier: 'max_20x',
    plan: { tier: 'ultra', label: 'Ultra', raw_tier: 'max_20x' },
    pacing: {
      state: 'paced',
      score: 0.4,
      used_fraction: 0.2,
      expected_fraction: 0.5,
      depleted_window: null,
      nearest_reset_at_ms: now + 3 * DAY,
      basis: 'weekly',
    },
    limit_eta: { weekly: { state: 'not_before_reset', at_ms: null } },
  } satisfies Partial<AccountLimits>;
  return [
    currentAccount(now, 'claude:verified-a', [weekly(now, { used_percent: 20 })], absent),
    currentAccount(
      now,
      'claude:verified-b',
      [window(now, { used_percent: 95 }), weekly(now, { used_percent: 20 })],
      absent,
    ),
    currentAccount(now, 'claude:capped-c', [window(now), weekly(now)]),
  ];
}

const HUB: AccountLimitsView = { origin: 'hub', hub: 'hub-invented', as_of_ms: null };

function fallbackView(now: number): AccountLimitsView {
  return {
    origin: 'local_fallback',
    hub: 'hub-invented',
    as_of_ms: now - 10 * MINUTE,
    hub_unreachable_since_ms: now - 5 * MINUTE,
    reason: 'unreachable',
    scope: 'fleet',
  };
}

const LOCAL_ONLY: AccountLimitsView = { origin: 'local_only', as_of_ms: null };

// =============================================================================
// The one-layout assertion
// =============================================================================

interface Expected {
  /** Account rows the table holds. */
  rows: number;
  /** The table body's placeholder, when there is no row. */
  placeholder?: TablePlaceholderKind;
  /** The view line region's origin and whether it is a warning banner. */
  origin: string;
  banner: boolean;
  /** Words the view line must contain; `''` for an empty (pending) line. */
  viewText: string;
}

/** Text without the sort headers' arrow glyph, trimmed. */
function headerText(cell: Element): string {
  return (cell.textContent ?? '').replace('▾', '').trim();
}

/**
 * A missing field's dash: the glyph hidden from assistive technology, the
 * cell named by visually hidden text (a `title` alone is not reliably
 * announced).
 */
function expectNamedDash(cell: Element, name: string): void {
  expect(cell.querySelector('[aria-hidden="true"]')?.textContent).toBe('—');
  expect(cell.querySelector('.sr-only')?.textContent).toBe(name);
}

/**
 * The structure every state shares (spec § WebUI dashboard, "One adaptive
 * layout"), then the state's own line and placeholder.
 */
function expectOneLayout(expected: Expected): void {
  const dashboards = screen.getAllByTestId('account-limits-dashboard');
  expect(dashboards).toHaveLength(1);
  const dashboard = dashboards[0]!;

  // The toolbar is always there.
  for (const id of [
    'account-limits-sort',
    'account-limits-filter-provider',
    'account-limits-filter-state',
    'account-limits-refresh-all',
    'account-limits-live',
  ]) {
    expect(screen.getByTestId(id), id).toBeTruthy();
  }

  // The view line region, with the state's banner or line.
  const view = screen.getByTestId('account-limits-view');
  expect(view.getAttribute('role')).toBe('status');
  expect(view.getAttribute('data-origin')).toBe(expected.origin);
  expect(view.getAttribute('data-banner')).toBe(expected.banner ? 'true' : 'false');
  if (expected.viewText === '') {
    expect(screen.getByTestId('account-limits-view-text').textContent).toBe('');
  } else {
    expect(view.textContent).toContain(expected.viewText);
  }

  // The dense table: always at least one, every one with the same headers,
  // the Data column the one that collapses below `md`.
  const tables = [...dashboard.querySelectorAll('table')];
  expect(tables.length).toBeGreaterThan(0);
  for (const table of tables) {
    const heads = [...table.querySelectorAll('thead th')];
    expect(heads.map(headerText)).toEqual(HEADERS);
    expect(heads[5]!.className).toContain('hidden');
    expect(heads[5]!.className).toContain('md:table-cell');
  }
  expect(screen.getAllByTestId('account-limits-resets-header')).toHaveLength(tables.length);

  // No second layout: every account is a `<tbody>` of a table, never a card.
  for (const card of dashboard.querySelectorAll('[data-testid^="account-limits-card-"]')) {
    expect(card.tagName).toBe('TBODY');
    expect(card.closest('table')).not.toBeNull();
  }

  const rows = [...dashboard.querySelectorAll('tr[data-testid^="account-limits-row-"]')];
  expect(rows).toHaveLength(expected.rows);
  for (const row of rows) {
    const id = row.getAttribute('data-testid')!.replace('account-limits-row-', '');
    // One cell per column.
    expect(row.querySelectorAll(':scope > th, :scope > td')).toHaveLength(HEADERS.length);
    // The provider icon badge, named by the provider.
    const icon = row.querySelector(`[data-testid="account-limits-provider-icon-${id}"]`);
    expect(icon?.getAttribute('role')).toBe('img');
    expect(icon?.getAttribute('aria-label')).toBeTruthy();
    // No percentage printed in a row (AL44).
    expect(row.textContent).not.toMatch(/\d\s*%/);
    // Each bar has its ETA line under it, or the cell its named placeholder.
    for (const bar of ['5h', 'weekly']) {
      const meter = row.querySelector(`[data-testid="account-limits-${bar}-${id}-meter"]`);
      const noCap = row.querySelector(`[data-testid="account-limits-${bar}-${id}-no-cap"]`);
      const reset = row.querySelector(`[data-testid="account-limits-${bar}-${id}-reset"]`);
      if (meter !== null) {
        expect(noCap, `${id} ${bar}: a bar or "No 5h cap", never both`).toBeNull();
        expect(reset, `${id} ${bar}: a bar or its reset time, never both`).toBeNull();
        const eta = row.querySelector(`[data-testid="account-limits-${bar}-${id}-eta"]`);
        expect(eta, `${id} ${bar} eta`).not.toBeNull();
        expect(eta!.getAttribute('title')).toBeTruthy();
        expect((eta!.textContent ?? '').trim()).not.toBe('');
      } else if (noCap !== null) {
        // AL48: the 5h cell of an account with no 5-hour limit adapts to
        // "No 5h cap", named; no bar, marker, share or ETA line.
        expect(bar).toBe('5h');
        expect(noCap.textContent).toBe('No 5h cap');
        expect(noCap.getAttribute('aria-label')).toBe(NO_CAP_NAME);
        expect(noCap.getAttribute('title')).toBe(NO_CAP_NAME);
        expect(row.querySelector(`[data-testid="account-limits-${bar}-${id}-eta"]`)).toBeNull();
        expect(noCap.closest('td')!.querySelector('[role="meter"]')).toBeNull();
      } else if (reset !== null) {
        // AL51: a rolled-over window's cell is its reset time, named; no
        // bar, dashed track, marker, share or ETA line.
        expect(reset.textContent).toMatch(/^reset (at .+|since)$/);
        expect(reset.getAttribute('aria-label')).toMatch(
          / limit reset (at .+|since); not read since$/,
        );
        expect(reset.getAttribute('title')).toBe(reset.getAttribute('aria-label'));
        expect(row.querySelector(`[data-testid="account-limits-${bar}-${id}-eta"]`)).toBeNull();
        expect(reset.closest('td')!.querySelector('[role="meter"]')).toBeNull();
        expect(reset.closest('td')!.querySelector('[class*="dashed"]')).toBeNull();
      } else {
        const none = row.querySelector(`[data-testid="account-limits-${bar}-${id}-none"]`);
        expect(none, `${id} ${bar} placeholder`).not.toBeNull();
        expect(none!.getAttribute('title')).toMatch(/^No .* window reported$/);
        expectNamedDash(none!, none!.getAttribute('title')!);
      }
    }
    // The reset times: compact, the friendly clock time on hover; or a
    // named dash.
    const resets = [...row.querySelectorAll('[data-testid^="account-limits-reset-"]')];
    expect(resets.length).toBeGreaterThan(0);
    for (const reset of resets) {
      if (reset.getAttribute('data-testid')!.endsWith('-none')) {
        expect(reset.getAttribute('title')).toBe('No reset time reported');
        expectNamedDash(reset, 'No reset time reported');
      } else if (reset.getAttribute('data-testid')!.endsWith('-rolling_5h-no-cap')) {
        // AL48: an absent 5-hour limit has no reset; its side is a named dash.
        expect(reset.getAttribute('title')).toBe(NO_CAP_NAME);
        expectNamedDash(reset, NO_CAP_NAME);
      } else {
        expect(reset.textContent).toMatch(/^(5h|wk) \S+$/);
        expect(reset.getAttribute('title')).toMatch(/resets at .*\d{2}:\d{2}$/);
      }
    }
    // The "Resets" (bankable) cell, and the Data cell that collapses.
    expect(row.querySelector(`[data-testid="account-limits-bankable-${id}"]`)).not.toBeNull();
    const data = row.querySelector(`[data-testid="account-limits-liveness-${id}"]`);
    expect(data?.closest('td')?.className).toContain('md:table-cell');
  }

  // Friendly times only: no raw ISO timestamp anywhere on the dashboard.
  expect(dashboard.textContent).not.toMatch(/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}/);

  // The placeholder takes the rows' place inside the table, under its headers.
  const placeholder = dashboard.querySelector('[data-testid="account-limits-placeholder"]');
  if (expected.placeholder === undefined) {
    expect(placeholder).toBeNull();
  } else {
    expect(expected.rows).toBe(0);
    expect(placeholder?.getAttribute('data-kind')).toBe(expected.placeholder);
    expect(placeholder?.closest('table')).not.toBeNull();
    expect(placeholder?.querySelector('td')?.getAttribute('colspan')).toBe(String(HEADERS.length));
    // Announced: its words are a status region inside the cell, which keeps
    // its table semantics.
    const status = placeholder?.querySelector('td [role="status"]');
    expect(status?.textContent).toContain(
      tablePlaceholder(expected.placeholder).title.replace('…', ''),
    );
    expect(placeholder?.querySelector('td')?.getAttribute('role')).toBeNull();
  }
}

// =============================================================================
// The real route, over a faked fetch and EventSource
// =============================================================================

/**
 * An `EventSource` that stays silent unless a test drives it: the list
 * answer is what the page shows. `fail` is a dropped stream (the page then
 * polls), `emit` a server event.
 */
class SilentEventSource {
  static readonly CONNECTING = 0;
  static readonly OPEN = 1;
  static readonly CLOSED = 2;
  static instances: SilentEventSource[] = [];
  readonly url: string;
  readyState = SilentEventSource.CONNECTING;
  onerror: ((event: Event) => void) | null = null;
  private readonly listeners = new Map<string, Array<(event: Event) => void>>();
  constructor(url: string) {
    this.url = url;
    SilentEventSource.instances.push(this);
  }
  addEventListener(type: string, listener: (event: Event) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), listener]);
  }
  close(): void {
    this.readyState = SilentEventSource.CLOSED;
  }
  emit(type: string, data: unknown): void {
    this.readyState = SilentEventSource.OPEN;
    const event = new MessageEvent(type, { data: JSON.stringify(data) });
    for (const listener of this.listeners.get(type) ?? []) listener(event);
  }
  fail(): void {
    const event = new Event('error');
    this.onerror?.(event);
    for (const listener of this.listeners.get('error') ?? []) listener(event);
  }
}

let answer: () => Response | Promise<Response>;
/** The refresh POSTs the page sent, by path. */
let refreshPosts: string[] = [];

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

async function settle(): Promise<void> {
  for (let i = 0; i < 20; i += 1) await Promise.resolve();
  await vi.advanceTimersByTimeAsync(0);
}

function renderPage(): void {
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MemoryRouter history={history}>
      <Route
        path="/"
        component={() => (
          <MetaProvider>
            <PortalAccountLimitsPage />
          </MetaProvider>
        )}
      />
    </MemoryRouter>
  ));
}

beforeEach(() => {
  vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
  SilentEventSource.instances = [];
  refreshPosts = [];
  vi.stubGlobal('EventSource', SilentEventSource);
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const request =
        input instanceof Request
          ? input
          : new Request(new URL(String(input), 'http://localhost'), init);
      const path = new URL(request.url, 'http://localhost').pathname;
      if (path.endsWith('/refresh') && request.method === 'POST') {
        refreshPosts.push(path);
        return json(202, { accounts: [], skipped: [] });
      }
      if (path !== '/api/v1/account-limits') {
        return json(404, { type: 'about:blank', title: 'not found', status: 404 });
      }
      return answer();
    }),
  );
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

/** One row of the state matrix: the daemon's answer and what the page must show. */
interface PageCase {
  state: string;
  answer: (now: number) => Response | Promise<Response>;
  expected: Expected;
  /** What else the state must show (its cells, its banner). */
  extra?: () => void;
}

const list = (now: number, accounts: AccountLimits[], view?: AccountLimitsView) =>
  json(200, { now_ms: now, accounts, ...(view ? { view } : {}) } satisfies AccountLimitsList);

const PAGE_CASES: PageCase[] = [
  {
    state: 'hub view (the view line)',
    answer: now => list(now, mixedAccounts(now), HUB),
    expected: {
      rows: 4,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    },
  },
  {
    state: 'local_fallback (the warning banner)',
    answer: now => list(now, mixedAccounts(now), fallbackView(now)),
    expected: {
      rows: 4,
      origin: 'local_fallback',
      banner: true,
      viewText: 'Hub hub-invented unreachable since',
    },
    extra: () => {
      const view = screen.getByTestId('account-limits-view');
      expect(view.textContent).toContain("showing this device's local copy as of");
      expect(view.textContent).toContain('⚠');
    },
  },
  {
    state: 'local_only (the info line)',
    answer: now => list(now, mixedAccounts(now), LOCAL_ONLY),
    expected: {
      rows: 4,
      origin: 'local_only',
      banner: false,
      viewText: "This device's data only (no hub configured)",
    },
  },
  {
    state: 'local, no view field (a daemon older than AL40)',
    answer: now => list(now, mixedAccounts(now)),
    expected: {
      rows: 4,
      origin: 'local',
      banner: true,
      viewText: 'this daemon does not report a hub view',
    },
  },
  {
    state: 'fresh, stale and rolled-over readings, and no reading yet',
    answer: now => list(now, mixedAccounts(now), HUB),
    expected: { rows: 4, origin: 'hub', banner: false, viewText: 'Fleet view from hub' },
    extra: () => {
      const freshness = (id: string) =>
        screen.getByTestId(`account-limits-liveness-${id}`).getAttribute('data-freshness');
      expect(freshness('claude-fresh-a')).toBe('fresh');
      expect(freshness('claude-stale-b')).toBe('stale');
      // AL51: the rolled-over row keeps the six cells, the reset-only cell
      // in the 5h column in place of the bar, its weekly bar beside it.
      const rolled = screen.getByTestId('account-limits-row-claude-rolled-c');
      expect(rolled.querySelectorAll(':scope > th, :scope > td')).toHaveLength(HEADERS.length);
      const reset = screen.getByTestId('account-limits-5h-claude-rolled-c-reset');
      expect(reset.closest('td')!.parentElement).toBe(rolled);
      expect([...rolled.children].indexOf(reset.closest('td')!)).toBe(1);
      expect(reset.textContent).toMatch(/^reset at /);
      expect(screen.queryByTestId('account-limits-5h-claude-rolled-c-meter')).toBeNull();
      expect(screen.getByTestId('account-limits-weekly-claude-rolled-c-meter')).toBeTruthy();
      expect(rolled.textContent).not.toMatch(/presumed/);
      // No reading yet: the same row, its cells' placeholders.
      expect(screen.getByTestId('account-limits-5h-codex-unread-d-none')).toBeTruthy();
      expect(screen.getByTestId('account-limits-weekly-codex-unread-d-none')).toBeTruthy();
      expect(screen.getByTestId('account-limits-reset-codex-unread-d-none')).toBeTruthy();
      expect(screen.getByTestId('account-limits-liveness-codex-unread-d').textContent).toContain(
        'no data',
      );
    },
  },
  {
    state: 'an empty list',
    answer: now => list(now, [], HUB),
    expected: {
      rows: 0,
      placeholder: 'empty',
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    },
    extra: () => {
      expect(screen.getByTestId('account-limits-empty').textContent).toContain('No accounts yet');
    },
  },
  {
    state: 'loading (no answer yet)',
    answer: () => new Promise<Response>(() => {}),
    expected: { rows: 0, placeholder: 'loading', origin: 'pending', banner: false, viewText: '' },
    extra: () => {
      expect(screen.getByTestId('account-limits-loading').textContent).toContain(
        'Loading account limits',
      );
      expect(screen.getByTestId('account-limits-refresh-all').getAttribute('aria-disabled')).toBe(
        'true',
      );
      expect(screen.queryByTestId('account-limits-error')).toBeNull();
    },
  },
  {
    state: 'error (the daemon unreachable)',
    answer: () => json(503, { type: 'about:blank', title: 'Service Unavailable', status: 503 }),
    expected: {
      rows: 0,
      placeholder: 'unavailable',
      origin: 'pending',
      banner: false,
      viewText: '',
    },
    extra: () => {
      expect(screen.getByTestId('account-limits-error').getAttribute('role')).toBe('alert');
      expect(screen.getByTestId('account-limits-unavailable').textContent).toContain(
        'could not be read',
      );
      expect(screen.queryByTestId('account-limits-loading')).toBeNull();
    },
  },
  {
    state: 'an older server (no pacing, limit_eta or created_at_ms)',
    answer: now =>
      list(now, [olderServerAccount(now, 'claude:old-a'), olderServerAccount(now, 'claude:old-b')]),
    expected: {
      rows: 2,
      origin: 'local',
      banner: true,
      viewText: 'this daemon does not report a hub view',
    },
    extra: () => {
      // The ETA is evaluated from the windows: the 5-hour window has one,
      // the weekly window without a share has its named placeholder.
      expect(screen.getByTestId('account-limits-5h-claude-old-a-eta').textContent).toBe(
        'ok until reset',
      );
      const unknown = screen.getByTestId('account-limits-weekly-claude-old-a-eta');
      expect(unknown.getAttribute('data-state')).toBe('unknown');
      expect(unknown.textContent).toBe('No ETA');
      expect(unknown.querySelector('.sr-only')).not.toBeNull();
      expect(unknown.getAttribute('title')).toMatch(/^No ETA/);
    },
  },
  {
    state: 'verified, no 5-hour limit (AL48): only the 5h cell adapts',
    answer: now => list(now, noFiveHourLimitAccounts(now), HUB),
    expected: {
      rows: 3,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    },
    extra: () => {
      for (const id of ['claude-verified-a', 'claude-verified-b']) {
        expect(screen.getByTestId(`account-limits-5h-${id}-no-cap`).textContent).toBe('No 5h cap');
        expect(screen.queryByTestId(`account-limits-5h-${id}-meter`)).toBeNull();
        expect(screen.getByTestId(`account-limits-weekly-${id}-meter`)).toBeTruthy();
        expect(screen.getByTestId(`account-limits-reset-${id}-rolling_5h-no-cap`)).toBeTruthy();
        expect(screen.getByTestId(`account-limits-plan-${id}`).textContent).toBe('Claude · Ultra');
      }
      expect(screen.getAllByRole('img', { name: NO_CAP_NAME })).toHaveLength(2);
      // The capped account keeps its bar in the same column.
      expect(screen.getByTestId('account-limits-5h-claude-capped-c-meter')).toBeTruthy();
      expect(screen.queryByTestId('account-limits-5h-claude-capped-c-no-cap')).toBeNull();
    },
  },
  {
    state: 'a single account',
    answer: now =>
      list(now, [currentAccount(now, 'claude:solo-a', [window(now), weekly(now)])], HUB),
    expected: {
      rows: 1,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    },
  },
];

describe('one adaptive layout: the page in every data state', () => {
  it.each(PAGE_CASES)('$state', async ({ answer: respond, expected, extra }) => {
    const now = Date.now();
    answer = () => respond(now);
    renderPage();
    await settle();
    expectOneLayout(expected);
    extra?.();
  });

  it('every account filtered out: the filtered placeholder in the same table', async () => {
    const now = Date.now();
    answer = () => list(now, mixedAccounts(now), HUB);
    renderPage();
    await settle();
    fireEvent.change(screen.getByTestId('account-limits-filter-state'), {
      target: { value: 'limited' },
    });
    await settle();
    expectOneLayout({
      rows: 0,
      placeholder: 'filtered',
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    });
    expect(screen.getByTestId('account-limits-filtered-empty').textContent).toContain(
      'No account matches these filters',
    );
  });

  it('keeps the table when the list arrives after loading, and the placeholder goes', async () => {
    const now = Date.now();
    let deliver: (response: Response) => void = () => {};
    answer = () => new Promise<Response>(resolve => (deliver = resolve));
    renderPage();
    await settle();
    expectOneLayout({
      rows: 0,
      placeholder: 'loading',
      origin: 'pending',
      banner: false,
      viewText: '',
    });
    const table = screen.getByTestId('account-limits-table-all');

    deliver(list(now, mixedAccounts(now), HUB));
    await settle();
    expectOneLayout({
      rows: 4,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    });
    // The same table element: the layout did not change, its body did.
    expect(screen.getByTestId('account-limits-table-all')).toBe(table);
  });
});

describe('one adaptive layout: the transitions between states', () => {
  it('keeps "Refresh all" in place but unusable until the list is read, then usable', async () => {
    const now = Date.now();
    let deliver: (response: Response) => void = () => {};
    answer = () => new Promise<Response>(resolve => (deliver = resolve));
    renderPage();
    await settle();
    const button = screen.getByTestId('account-limits-refresh-all');
    expect(button.getAttribute('aria-disabled')).toBe('true');
    // `aria-disabled`, not `disabled`: it keeps keyboard focus, and neither a
    // click nor a keyboard activation (which a browser turns into a click)
    // sends anything.
    expect(button.hasAttribute('disabled')).toBe(false);
    button.focus();
    expect(document.activeElement).toBe(button);
    fireEvent.click(button);
    fireEvent.keyDown(button, { key: 'Enter' });
    fireEvent.keyUp(button, { key: ' ' });
    await settle();
    expect(refreshPosts).toEqual([]);

    deliver(list(now, mixedAccounts(now), HUB));
    await settle();
    expect(screen.getByTestId('account-limits-refresh-all')).toBe(button);
    expect(button.hasAttribute('aria-disabled')).toBe(false);
    fireEvent.click(button);
    await settle();
    expect(refreshPosts).toEqual(['/api/v1/account-limits/refresh']);
  });

  it('keeps the last rows, not a placeholder, when a later read fails', async () => {
    const now = Date.now();
    answer = () => list(now, mixedAccounts(now), HUB);
    renderPage();
    await settle();
    expectOneLayout({
      rows: 4,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    });

    // The stream drops, the page polls, and the poll's read fails.
    answer = () => json(503, { type: 'about:blank', title: 'Service Unavailable', status: 503 });
    SilentEventSource.instances[0]!.fail();
    await vi.advanceTimersByTimeAsync(60_000);
    await settle();
    expect(screen.getByTestId('account-limits-error').getAttribute('role')).toBe('alert');
    expectOneLayout({
      rows: 4,
      origin: 'hub',
      banner: false,
      viewText: 'Fleet view from hub hub-invented',
    });
  });

  it('keeps the "could not be read" placeholder under the error while no list has arrived', async () => {
    answer = () => json(503, { type: 'about:blank', title: 'Service Unavailable', status: 503 });
    renderPage();
    await settle();
    expectOneLayout({
      rows: 0,
      placeholder: 'unavailable',
      origin: 'pending',
      banner: false,
      viewText: '',
    });
    // The stream delivers an event that carries no list (a view change):
    // the page still has nothing to show and its error stands, so the
    // placeholder must not claim it is loading.
    SilentEventSource.instances[0]!.emit('view', HUB);
    await settle();
    expect(screen.getByTestId('account-limits-error')).toBeTruthy();
    expectOneLayout({
      rows: 0,
      placeholder: 'unavailable',
      origin: 'pending',
      banner: false,
      viewText: '',
    });
  });
});

// =============================================================================
// The component alone
// =============================================================================

function renderDashboard(model: DashboardModel, sort: 'underutilization' | 'provider'): void {
  render(() => (
    <AccountLimitsDashboard
      model={model}
      sort={sort}
      onSortChange={() => {}}
      filters={DEFAULT_FILTERS}
      onFiltersChange={() => {}}
      live="live"
      onRefreshAll={() => {}}
      refreshAll={{ label: 'Refresh all', disabled: false, busy: false, status: null }}
    />
  ));
}

describe('one adaptive layout: the component', () => {
  const NOW = Date.UTC(2026, 10, 2, 12, 0, 0);
  const clock = { timeZone: 'UTC', locale: 'en-GB' };

  it.each(['underutilization', 'provider'] as const)(
    'draws one table with the placeholder for each empty state (%s order)',
    sort => {
      const models: Array<[TablePlaceholderKind, DashboardModel]> = [
        ['loading', toPendingDashboardModel('loading')],
        ['unavailable', toPendingDashboardModel('unavailable')],
        ['empty', toDashboardModel([], sort, DEFAULT_FILTERS, NOW, { view: HUB, clock })],
        [
          'filtered',
          toDashboardModel(
            mixedAccounts(NOW),
            sort,
            { ...DEFAULT_FILTERS, state: 'limited' },
            NOW,
            { view: HUB, clock },
          ),
        ],
      ];
      for (const [kind, model] of models) {
        renderDashboard(model, sort);
        expectOneLayout({
          rows: 0,
          placeholder: kind,
          origin: model.viewLine.origin,
          banner: model.viewLine.banner,
          viewText: model.viewLine.text,
        });
        // One flat table, no group heading of a provider that has no row.
        expect(screen.getAllByRole('table')).toHaveLength(1);
        expect(screen.queryByRole('heading', { level: 2 })).toBeNull();
        cleanup();
      }
    },
  );

  it('draws the same DOM at a phone width and a desktop width (the collapse is CSS only)', () => {
    const model = toDashboardModel(mixedAccounts(NOW), 'underutilization', DEFAULT_FILTERS, NOW, {
      view: HUB,
      clock,
    });
    const at = (width: number): string => {
      vi.stubGlobal('innerWidth', width);
      renderDashboard(model, 'underutilization');
      expectOneLayout({
        rows: 4,
        origin: 'hub',
        banner: false,
        viewText: 'Fleet view from hub hub-invented',
      });
      const html = screen.getByTestId('account-limits-dashboard').outerHTML;
      cleanup();
      return html;
    };
    const narrow = at(375);
    const wide = at(1280);
    expect(narrow).toBe(wide);
    // What collapses does so by its classes: the agent and plan line below
    // `sm`, the Data column below `md`.
    expect(narrow).toContain('hidden truncate text-[11px] text-muted sm:block');
    expect(narrow).toContain('hidden px-3 py-2 md:table-cell');
  });

  it("renders an older server's accounts without throwing, in the same layout", () => {
    const accounts = [olderServerAccount(NOW, 'claude:old-a')];
    const model = toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, { clock });
    expect(() => renderDashboard(model, 'underutilization')).not.toThrow();
    expectOneLayout({
      rows: 1,
      origin: 'local',
      banner: true,
      viewText: 'this daemon does not report a hub view',
    });
  });
});

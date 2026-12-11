/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The runway chip, the account popup and Switch Account of the task details
 * page (WPAR-AREQ3 and WPAR-AREQ4 of specs/WebUI-PRD.md; SVSB-AREQ7 and
 * § Account popup of specs/Session-Viewer-Status-Bar.md).
 *
 * The expected texts are the literals of the TUI's tests of the same features
 * (`crates/ah-tui/src/view_model/account_popup.rs`,
 * `crates/ah-tui/tests/status_row_account.rs`,
 * `crates/ah-tui/tests/account_switch_picker.rs`): the WebUI renders the same
 * content, and its fixtures are those tests' served answers (`served_limits`,
 * `served_picker`), typed with the REST contract's own types.
 *
 * Mocks, justified: the services are stubs that count their calls and answer the
 * contract's fixtures, because this file covers the view model's rules and
 * request discipline without a hub; the real routes are covered by the Rust
 * suites, the REST client's wire shapes by `js-libs/rest-client/tests/
 * account-switch.test.ts`, and the page in a browser by the Playwright spec
 * `status-row-parity-account-switch.spec.ts`. No timers are used: the VM holds
 * none, and the clock is a variable.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClientError } from '@agent-harbor/rest-client';
import type {
  AccountLimits,
  AccountLimitsList,
  AccountPickerItems,
  AccountRunways,
  AccountSwitchRequest,
  AccountSwitchResponse,
} from '@agent-harbor/rest-client';
import {
  AccountPopupVM,
  accountPopupRows,
  costPopupAccount,
  findAccount,
  runwaySegment,
  shortDuration,
  switchCostText,
  switchFailureWords,
  switchNotes,
  switchRequestFor,
  switchTargetText,
  type AccountPopupServices,
  type AccountSnapshot,
} from '../../../../shared/src/viewmodel/account-popup-vm';
import type { ColdCost } from '../../../../shared/src/viewmodel/context-breakdown-vm';

/** 2026-11-10 12:00:00 UTC, the TUI tests' fixed "now". */
const NOW = 1_794_312_000_000;
const MIN = 60_000;

function window(kind: string, used: number, resetInMin: number | null, status = 'ok') {
  return {
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: used,
    used: null,
    limit_value: null,
    unit: null,
    status,
    reset_at_ms: resetInMin === null ? null : NOW + resetInMin * MIN,
    window_seconds: null,
    observed_at_ms: NOW,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: null,
    device_id: 'laptop',
  };
}

function account(
  windows: ReturnType<typeof window>[],
  runway: AccountRunways | null | undefined,
  name = 'work-api',
): AccountLimits {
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
    ...(runway === undefined ? {} : { runway }),
  } as unknown as AccountLimits;
}

/** The TUI's `Served::Binding` account: the 5-hour window exhausts in 100 minutes. */
const BINDING: AccountRunways = {
  rolling_5h: { state: 'exhausts_at', at_ms: NOW + 100 * MIN, rate_pct_per_hour: 22.8 },
  weekly: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 1.2 },
  binding: 'rolling_5h',
};

function servedAccount(name: string): AccountLimits {
  return account([window('rolling_5h', 62, 160), window('weekly', 31, 4560)], BINDING, name);
}

const LIMITS = { now_ms: NOW, accounts: [servedAccount('work-api'), servedAccount('backup')] };

/** What `GET /api/v1/account-picker?agent=claude&sessionId=..` serves in the TUI's tests. */
function picker(pinned = false): AccountPickerItems {
  return {
    agent: 'claude',
    pinned,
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
        resetsAtMs: NOW + 160 * MIN,
        disabled: { reason: 'current', message: "this session's account now" },
      },
      {
        account: 'backup',
        plan: 'Claude Pro',
        authMode: 'subscription',
        current: false,
        headroom: { window: '5h', remainingFraction: 0.64 },
        resetsAtMs: NOW + 65 * MIN,
        disabled: null,
      },
      {
        account: 'spare',
        plan: 'Claude Max 5x',
        authMode: 'subscription',
        current: false,
        headroom: { window: 'weekly', remainingFraction: 0 },
        resetsAtMs: NOW + 3000 * MIN,
        disabled: {
          reason: 'limited',
          message: 'weekly limit, resets in 2d 1h',
          untilMs: NOW + 3000 * MIN,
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
  };
}

// ---------------------------------------------------------------------------
// The chip: the TUI's `runway_segment` tests, as literals
// ---------------------------------------------------------------------------

describe('the runway chip (SVSB-AREQ7, AL-AREQ13)', () => {
  it('says the time to the binding window, in the warning color under 30 minutes', () => {
    const served = account([window('rolling_5h', 40, 180)], {
      rolling_5h: { state: 'exhausts_at', at_ms: NOW + 100 * MIN, rate_pct_per_hour: 36 },
      weekly: null,
      binding: 'rolling_5h',
    });
    expect(runwaySegment(served, NOW)).toEqual({ text: '⟳ 1h40m', tone: 'normal' });
    expect(runwaySegment(served, NOW + 80 * MIN)).toEqual({ text: '⟳ 20m', tone: 'warning' });
    // The boundary is the spec's 30 minutes: 45m and exactly 30m are in the text color.
    for (const [elapsed, left, tone] of [
      [55, '45m', 'normal'],
      [70, '30m', 'normal'],
      [71, '29m', 'warning'],
    ] as const) {
      expect(runwaySegment(served, NOW + elapsed * MIN), `${left} left`).toEqual({
        text: `⟳ ${left}`,
        tone,
      });
    }
  });

  it('says the nearest reset when no window exhausts before it, and with a hub that serves no runway', () => {
    const served = account([window('rolling_5h', 10, 120), window('weekly', 20, 3 * 24 * 60)], {
      rolling_5h: { state: 'not_before_reset', at_ms: null, rate_pct_per_hour: 2 },
      weekly: { state: 'idle', at_ms: null, rate_pct_per_hour: 0 },
      binding: null,
    });
    expect(runwaySegment(served, NOW)?.text).toBe('⟳ resets 2h');
    const bare = account([window('rolling_5h', 10, 45)], undefined);
    expect(runwaySegment(bare, NOW)?.text).toBe('⟳ resets 45m');
  });

  it('is in the error color until the last limited window resets', () => {
    const served = account([window('rolling_5h', 100, 70, 'limited')], {
      rolling_5h: { state: 'limited', at_ms: NOW + 70 * MIN, rate_pct_per_hour: 0 },
      weekly: null,
      binding: null,
    });
    expect(runwaySegment(served, NOW)).toEqual({ text: '⟳ resets 1h10m', tone: 'error' });
  });

  it('is not shown for an account without a window, or with no reset ahead', () => {
    expect(runwaySegment(account([], undefined), NOW)).toBeNull();
    expect(runwaySegment(account([window('rolling_5h', 10, null)], undefined), NOW)).toBeNull();
    // A window that reset is not ahead.
    expect(runwaySegment(account([window('rolling_5h', 10, -1)], undefined), NOW)).toBeNull();
  });

  it('says durations in the account limits page words', () => {
    expect(shortDuration(30_000)).toBe('<1m');
    expect(shortDuration(22 * MIN)).toBe('22m');
    expect(shortDuration(2 * 60 * MIN)).toBe('2h');
    expect(shortDuration(72 * MIN)).toBe('1h12m');
    expect(shortDuration((3 * 24 * 60 + 4 * 60) * MIN)).toBe('3d4h');
    expect(shortDuration(3 * 24 * 60 * MIN)).toBe('3d');
  });
});

// ---------------------------------------------------------------------------
// The popup's rows: the TUI's `binding_popup_rows`
// ---------------------------------------------------------------------------

const snapshot = (over: Partial<AccountSnapshot> = {}): AccountSnapshot => ({
  list: LIMITS as unknown as AccountLimitsList,
  listErrorStatus: null,
  alternates: { kind: 'ready', items: picker() },
  switch: { kind: 'idle' },
  ...over,
});

const figure = (label: string, value: string) => ({ kind: 'figure', label, value });
const heading = (text: string) => ({ kind: 'heading', text });
const note = (text: string) => ({ kind: 'note', text });

describe('the account popup rows (SVSB § Account popup)', () => {
  it('lists the account, its windows with burn rate and runway, then the alternates it can move to', () => {
    expect(accountPopupRows('work-api', snapshot(), NOW)).toEqual([
      heading('work-api'),
      figure('Plan', 'Claude Max 20x'),
      heading('5-hour window'),
      figure('Used', '62%'),
      figure('Resets in', '2h40m'),
      figure('Burn rate', '22.8%/h'),
      figure('Runway', '1h40m'),
      heading('Weekly window'),
      figure('Used', '31%'),
      figure('Resets in', '3d4h'),
      figure('Burn rate', '1.2%/h'),
      figure('Runway', 'not before the reset'),
      heading('Alternates'),
      // The limited and the policy-denied accounts are not alternates, and the
      // session's own is not its own alternate.
      figure('backup · Claude Pro', '64% left (5h) · resets in 1h 5m'),
    ]);
  });

  it('says a session launched with a named account lists none', () => {
    const rows = accountPopupRows(
      'work-api',
      snapshot({ alternates: { kind: 'ready', items: picker(true) } }),
      NOW,
    );
    expect(rows.slice(-2)).toEqual([
      heading('Alternates'),
      note('launched with a named account: the proxy picks no alternate'),
    ]);
    expect(JSON.stringify(rows)).not.toContain('backup');
  });

  it('says what it does not know instead of guessing', () => {
    expect(accountPopupRows(null, snapshot(), NOW)).toEqual([
      note('no request of this session has named its account yet'),
    ]);
    expect(accountPopupRows('work-api', snapshot({ list: null }), NOW)).toEqual([
      heading('work-api'),
      figure('Account', 'checking…'),
    ]);
    expect(accountPopupRows('work-api', snapshot({ list: null, listErrorStatus: 0 }), NOW)).toEqual(
      [heading('work-api'), note('the hub did not answer')],
    );
    expect(accountPopupRows('ghost', snapshot(), NOW)).toEqual([
      heading('ghost'),
      note('the hub lists no such account'),
    ]);
    // A hub that stops answering leaves the last answer, and says so.
    const rows = accountPopupRows('work-api', snapshot({ listErrorStatus: 503 }), NOW);
    expect(rows[2]).toEqual(note('the hub answered HTTP 503; showing the last answer'));
    expect(
      accountPopupRows('work-api', snapshot({ alternates: { kind: 'loading' } }), NOW).slice(-2),
    ).toEqual([heading('Alternates'), figure('Alternates', 'checking…')]);
  });

  it('shows the served runway state in words and unknown for what is not served', () => {
    const served = account([window('rolling_5h', 100, 70, 'limited')], {
      rolling_5h: { state: 'limited', at_ms: NOW + 70 * MIN, rate_pct_per_hour: null },
      weekly: null,
      binding: null,
    });
    const rows = accountPopupRows(
      'work-api',
      snapshot({ list: { now_ms: NOW, accounts: [served] } as unknown as AccountLimitsList }),
      NOW,
    );
    expect(rows).toContainEqual(figure('Burn rate', 'unknown'));
    expect(rows).toContainEqual(figure('Runway', 'limited'));
  });

  it('cleans a served name of control characters', () => {
    expect(accountPopupRows('wo\u001b[31mrk\n', snapshot(), NOW)).toEqual([
      heading('wo[31mrk'),
      note('the hub lists no such account'),
    ]);
    // And a long one is cut, with an ellipsis, at 48 characters.
    const long = accountPopupRows('x'.repeat(100), snapshot(), NOW)[0];
    expect(long).toEqual(heading(`${'x'.repeat(47)}…`));
  });

  it('finds an account by its id or by its registry name', () => {
    const list = LIMITS as unknown as AccountLimitsList;
    expect(findAccount(list, 'claude:backup')?.name).toBe('backup');
    expect(findAccount(list, 'backup')?.account_id).toBe('claude:backup');
    expect(findAccount(list, 'nobody')).toBeUndefined();
  });
});

// ---------------------------------------------------------------------------
// The words of the confirmation and of the refusals
// ---------------------------------------------------------------------------

describe('the confirmation and the refusals, in the spec words', () => {
  it('has the four forms of the cost line', () => {
    const cases: Array<[ColdCost, string]> = [
      [
        { kind: 'warm', microUsd: 79_200 },
        'The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm',
      ],
      [{ kind: 'counting' }, 'The next request rewrites the cached prefix: counting…'],
      [{ kind: 'unknown' }, 'The next request rewrites the cached prefix: cost not known'],
      [
        { kind: 'expired' },
        'The next request rewrites the cached prefix: the cache has expired: no extra cost',
      ],
    ];
    for (const [cost, text] of cases) expect(switchCostText(cost)).toBe(text);
    // A figure from a dollar up has two decimals, as the breakdown's `Cost if cold` row words it.
    expect(switchCostText({ kind: 'warm', microUsd: 12_340_000 })).toContain('about ~$12.34 if');
  });

  it('names an account, or for an Auto entry the account the strategy picks', () => {
    const items = picker();
    expect(switchTargetText({ kind: 'account', account: 'backup' }, items)).toBe(
      'Switch to backup',
    );
    for (const [strategy, title] of [
      ['balanced', 'Balanced (default)'],
      ['highest-limit', 'Highest limit'],
      ['round-robin', 'Round robin'],
    ] as const) {
      expect(
        switchTargetText({ kind: 'strategy', strategy, isDefault: strategy === 'balanced' }, items),
      ).toBe(`Switch to the account ${title} picks`);
    }
  });

  it('sends target_account for an account and strategy for an Auto entry, never both', () => {
    expect(switchRequestFor({ kind: 'account', account: 'backup' })).toEqual({
      target_account: 'backup',
    });
    for (const strategy of ['balanced', 'highest-limit', 'round-robin']) {
      const request = switchRequestFor({ kind: 'strategy', strategy, isDefault: false });
      expect(request).toEqual({ strategy });
      expect(request).not.toHaveProperty('target_account');
    }
  });

  it('words every refusal and failure, and nothing the server wrote', () => {
    const cases: Array<[Parameters<typeof switchFailureWords>[0], string]> = [
      [{ status: 409, reason: 'pinned' }, 'the session was launched with a named account'],
      [{ status: 409, reason: 'no_alternate' }, 'no other account is permitted and not limited'],
      [{ status: 409, reason: 'target_not_permitted' }, 'that account cannot be used now'],
      [{ status: 400, code: 'unknown_strategy' }, 'the proxy host does not serve that strategy'],
      [{ status: 400 }, 'the hub refused the request'],
      [{ status: 429 }, 'another switch is in progress, try again'],
      [{ status: 502 }, 'the proxy answered with an error'],
      [{ status: 503 }, 'no proxy is serving this session'],
      [{ status: 504 }, 'the proxy did not answer in time'],
      [{ status: 418 }, 'the hub answered HTTP 418'],
      [{ status: 0 }, 'the hub did not answer'],
    ];
    for (const [failure, words] of cases) expect(switchFailureWords(failure), words).toBe(words);
  });

  it('says what became of the switch under the button', () => {
    expect(switchNotes({ kind: 'idle' })).toEqual([]);
    expect(switchNotes({ kind: 'sending' })).toEqual(['switching…']);
    expect(switchNotes({ kind: 'switched', previous: 'work-api', account: 'backup' })).toEqual([
      'Switched to backup: the next request uses it',
    ]);
    expect(switchNotes({ kind: 'failed', words: 'no proxy is serving this session' })).toEqual([
      'Not switched: no proxy is serving this session',
      'The session stays on its account',
    ]);
  });
});

// ---------------------------------------------------------------------------
// The view model: requests, the account, the switch
// ---------------------------------------------------------------------------

/** A stub hub that counts what it was asked and answers the fixtures. */
function makeHub(over: { pinned?: boolean; switchError?: unknown } = {}) {
  const calls = {
    limits: 0,
    pickers: [] as Array<{ agent: string; sessionId?: string | undefined }>,
    switches: [] as Array<{ sessionId: string; request: AccountSwitchRequest }>,
  };
  let limitsFailure: unknown = null;
  const clock = { now: NOW };
  const services: AccountPopupServices = {
    listAccountLimits: vi.fn(async () => {
      calls.limits += 1;
      if (limitsFailure) throw limitsFailure;
      return LIMITS as unknown as AccountLimitsList;
    }),
    getAccountPicker: vi.fn(async query => {
      calls.pickers.push(query);
      return picker(over.pinned ?? false);
    }),
    postAccountSwitch: vi.fn(async (sessionId, request): Promise<AccountSwitchResponse> => {
      calls.switches.push({ sessionId, request });
      if (over.switchError) throw over.switchError;
      return { previous_account: 'work-api', account: 'backup' };
    }),
    now: () => clock.now,
  };
  let cost: ColdCost = { kind: 'counting' };
  let breakdownAsks = 0;
  const vm = new AccountPopupVM(services, {
    coldCost: () => cost,
    ask: () => {
      breakdownAsks += 1;
    },
  });
  return {
    vm,
    calls,
    clock,
    setCost: (next: ColdCost) => {
      cost = next;
      vm.costChanged();
    },
    failLimits: (error: unknown) => {
      limitsFailure = error;
    },
    breakdownAsks: () => breakdownAsks,
  };
}

const usage = (account: string | undefined, completedAtMs: number) => ({
  type: 'llm_usage',
  ...(account === undefined ? {} : { account }),
  completedAtMs,
});

/** Lets the promises of the stub services settle. */
const settle = async () => {
  for (let i = 0; i < 8; i += 1) await Promise.resolve();
};

describe('the view model: which account, which requests', () => {
  it('asks nothing until a usage record names the session account, and reads the limits once then', async () => {
    const { vm, calls } = makeHub();
    vm.setSession('ses-1');
    vm.observe({ type: 'llm_usage', completedAtMs: NOW });
    vm.observe({ type: 'session_ended', account: 'backup' });
    await settle();
    expect(calls.limits).toBe(0);
    expect(vm.segment()).toBeNull();

    vm.observe(usage('work-api', NOW - MIN));
    await settle();
    expect(calls.limits).toBe(1);
    expect(vm.currentAccount).toBe('work-api');
    expect(vm.segment()).toEqual({ text: '⟳ 1h40m', tone: 'normal' });
    // The popup is not asked for: no alternates yet.
    expect(calls.pickers).toEqual([]);
  });

  it('follows the account of the latest request by completion time, whatever the arrival order', async () => {
    const { vm } = makeHub();
    vm.setSession('ses-1');
    vm.observe(usage('backup', NOW));
    vm.observe(usage('work-api', NOW - 5 * MIN));
    expect(vm.currentAccount).toBe('backup');
    vm.observe(usage('work-api', NOW + MIN));
    expect(vm.currentAccount).toBe('work-api');
    await settle();
  });

  it('counts the chip down against the clock, and re-reads only when told to', async () => {
    const { vm, calls, clock } = makeHub();
    vm.setSession('ses-1');
    vm.observe(usage('work-api', NOW));
    await settle();
    expect(vm.segment()?.text).toBe('⟳ 1h40m');
    clock.now = NOW + 55 * MIN;
    expect(vm.segment()).toEqual({ text: '⟳ 45m', tone: 'normal' });
    expect(calls.limits).toBe(1);
    vm.refresh();
    await settle();
    expect(calls.limits).toBe(2);
  });

  it('keeps the last answer when the hub stops answering, and says so in the popup', async () => {
    const { vm, calls, failLimits } = makeHub();
    vm.setSession('ses-1');
    vm.observe(usage('work-api', NOW));
    await settle();
    failLimits(new TypeError('Failed to fetch'));
    vm.refresh();
    await settle();
    expect(calls.limits).toBe(2);
    expect(vm.segment()?.text).toBe('⟳ 1h40m');
    expect(vm.rows()[2]).toEqual(note('the hub did not answer; showing the last answer'));
    failLimits(new ApiClientError('x', 503, { type: 't', title: 'x', status: 503, detail: '' }));
    vm.refresh();
    await settle();
    expect(vm.rows()[2]).toEqual(note('the hub answered HTTP 503; showing the last answer'));
  });

  it('opening the popup reads the limits and then the alternates of the account agent, once', async () => {
    const { vm, calls } = makeHub();
    vm.setSession('ses-1');
    vm.observe(usage('work-api', NOW));
    await settle();
    expect(calls.limits).toBe(1);

    vm.open();
    vm.open(); // an opening still awaited asks nothing again
    await settle();
    expect(calls.limits).toBe(2);
    expect(calls.pickers).toEqual([{ agent: 'claude', sessionId: 'ses-1' }]);
    expect(vm.switchButton()).toEqual({ state: 'enabled' });
    expect(vm.rows().slice(-2)).toEqual([
      heading('Alternates'),
      figure('backup · Claude Pro', '64% left (5h) · resets in 1h 5m'),
    ]);
  });

  it('a pinned session shows the button disabled with its reason, and nothing opens', async () => {
    const { vm, breakdownAsks } = makeHub({ pinned: true });
    vm.setSession('ses-1');
    vm.observe(usage('work-api', NOW));
    await settle();
    vm.open();
    await settle();
    expect(vm.switchButton()).toEqual({ state: 'disabled', reason: 'pinned' });
    expect(vm.beginSwitch()).toBeNull();
    expect(vm.switchPicker).toBeNull();
    expect(breakdownAsks()).toBe(0);
  });

  it('offers no button before the hub listed the account, and forgets everything with the session', async () => {
    const { vm } = makeHub();
    vm.setSession('ses-1');
    expect(vm.switchButton()).toBeNull();
    vm.observe(usage('work-api', NOW));
    await settle();
    expect(vm.switchButton()).toEqual({ state: 'enabled' });
    vm.setSession('ses-2');
    expect(vm.currentAccount).toBeNull();
    expect(vm.segment()).toBeNull();
    expect(vm.switchButton()).toBeNull();
  });
});

describe('the view model: Switch Account', () => {
  async function opened() {
    const hub = makeHub();
    hub.vm.setSession('ses-1');
    hub.vm.observe(usage('work-api', NOW));
    await settle();
    hub.vm.open();
    await settle();
    return hub;
  }

  /** Chooses the row `id` of the open picker and returns the picker. */
  function choose(vm: AccountPopupVM, id: string) {
    const picker = vm.beginSwitch()!;
    picker.setFilter('');
    const at = picker.rows.findIndex(row => row.id === id);
    expect(at, `row ${id}`).toBeGreaterThanOrEqual(0);
    picker.setHighlight(at);
    return picker;
  }

  it('opens the picker with the confirm step and sends nothing before Confirm', async () => {
    const { vm, calls, breakdownAsks } = await opened();
    const picker = choose(vm, 'account:backup');
    expect(breakdownAsks()).toBe(1);
    expect(picker.hasConfirmStep).toBe(true);
    // The Auto entries first, the default first, then every account.
    expect(picker.rows.map(row => row.id)).toEqual([
      'auto:balanced',
      'auto:highest-limit',
      'auto:round-robin',
      'account:work-api',
      'account:backup',
      'account:spare',
      'account:client-b',
    ]);

    picker.choose();
    expect(picker.confirming?.row.id).toBe('account:backup');
    expect(picker.confirming?.lines).toEqual([
      'Switch to backup',
      'The next request rewrites the cached prefix: counting…',
    ]);
    await settle();
    expect(calls.switches).toEqual([]);

    // Back keeps the list; Esc on the list closes without sending.
    picker.back();
    expect(picker.confirming).toBeNull();
    picker.dismiss();
    await settle();
    expect(calls.switches).toEqual([]);
  });

  it('Confirm sends target_account for an account and the strategy for an Auto entry', async () => {
    const { vm, calls } = await opened();
    const accountPicker = choose(vm, 'account:backup');
    accountPicker.choose();
    expect(accountPicker.confirm()).toBe(true);
    await settle();
    expect(calls.switches).toEqual([{ sessionId: 'ses-1', request: { target_account: 'backup' } }]);
    expect(vm.switchPicker).toBeNull();
    expect(vm.notes()).toEqual(['Switched to backup: the next request uses it']);

    const autoPicker = choose(vm, 'auto:highest-limit');
    autoPicker.choose();
    expect(autoPicker.confirming?.lines[0]).toBe('Switch to the account Highest limit picks');
    autoPicker.confirm();
    await settle();
    expect(calls.switches[1]).toEqual({
      sessionId: 'ses-1',
      request: { strategy: 'highest-limit' },
    });
    expect(calls.switches[1]?.request).not.toHaveProperty('target_account');
  });

  it('reads the limits and the alternates again after a switch the hub performed', async () => {
    const { vm, calls } = await opened();
    const before = { limits: calls.limits, pickers: calls.pickers.length };
    const picker = choose(vm, 'account:backup');
    picker.choose();
    picker.confirm();
    await settle();
    expect(calls.limits).toBe(before.limits + 1);
    expect(calls.pickers.length).toBe(before.pickers + 1);
  });

  it('redraws the cost line while the confirmation shows: counting, then each of the four forms', async () => {
    const { vm, setCost } = await opened();
    const picker = choose(vm, 'account:backup');
    picker.choose();
    const line = () => picker.confirming?.lines[1];
    expect(line()).toBe('The next request rewrites the cached prefix: counting…');
    setCost({ kind: 'warm', microUsd: 79_240 });
    expect(line()).toBe(
      'The next request rewrites the cached prefix: about ~$0.0792 if the cache is warm',
    );
    setCost({ kind: 'expired' });
    expect(line()).toBe(
      'The next request rewrites the cached prefix: the cache has expired: no extra cost',
    );
    setCost({ kind: 'unknown' });
    expect(line()).toBe('The next request rewrites the cached prefix: cost not known');
  });

  it('shows a refusal in words and leaves the session on its account', async () => {
    const error = new ApiClientError('x', 409, {
      type: 't',
      title: 'x',
      status: 409,
      detail: '',
      reason: 'no_alternate',
      message: 'ignored: the viewer words each reason itself',
    } as never);
    const { vm, calls } = makeHub({ switchError: error });
    vm.setSession('ses-1');
    vm.observe(usage('work-api', NOW));
    await settle();
    vm.open();
    await settle();
    const picker = choose(vm, 'auto:balanced');
    picker.choose();
    picker.confirm();
    await settle();
    expect(calls.switches).toHaveLength(1);
    expect(vm.notes()).toEqual([
      'Not switched: no other account is permitted and not limited',
      'The session stays on its account',
    ]);
    // The chip and the account stay: nothing in the page moved the session.
    expect(vm.currentAccount).toBe('work-api');
    // The answer belongs to the popup that asked it: the next opening clears it.
    vm.open();
    expect(vm.notes()).toEqual([]);
  });

  it('sends nothing while another switch awaits its answer', async () => {
    const { vm, calls } = await opened();
    void vm.send({ strategy: 'balanced' });
    void vm.send({ strategy: 'round-robin' });
    await settle();
    expect(calls.switches).toEqual([{ sessionId: 'ses-1', request: { strategy: 'balanced' } }]);
  });
});

// ---------------------------------------------------------------------------
// The cost popup's account rows (M16, SVSB-AREQ17, WPAR-AREQ1): the TUI's
// `the_cost_popup_names_the_account_and_its_limits_in_every_state`.
// ---------------------------------------------------------------------------

describe('the cost popup account rows (SVSB-AREQ17)', () => {
  const list = (accounts: AccountLimits[]) =>
    ({ now_ms: NOW, accounts }) as unknown as AccountLimitsList;
  const rows = (name: string | null, over: Partial<AccountSnapshot>) =>
    costPopupAccount(name, snapshot(over), NOW);

  it('names the account with its plan, and its 5-hour and weekly windows with their resets', () => {
    expect(rows('work-api', {})).toEqual({
      account: 'work-api · max_20x',
      limits: {
        parts: [
          `5h 62%, resets ${shortDuration(160 * MIN)}`,
          `week 31%, resets ${shortDuration(4560 * MIN)}`,
        ],
        limited: false,
      },
    });
  });

  it('no rows before a request names the account; checking…, unknown, and the last answer kept', () => {
    expect(rows(null, {})).toBeNull();
    expect(rows('work-api', { list: null })?.limits).toEqual({
      parts: ['checking…'],
      limited: false,
    });
    expect(rows('work-api', { list: null, listErrorStatus: 0 })?.limits).toEqual({
      parts: ['unknown'],
      limited: false,
    });
    expect(rows('work-api', { listErrorStatus: 503 })).toEqual(rows('work-api', {}));
    expect(rows('ghost', {})).toEqual({
      account: 'ghost',
      limits: { parts: ['unknown'], limited: false },
    });
  });

  it('a limited window reads limited, in the error color; the daily window is left to the account popup', () => {
    const limited = list([
      account([window('rolling_5h', 100, 70, 'limited'), window('weekly', 31, 4560)], null),
    ]);
    expect(rows('work-api', { list: limited })?.limits).toEqual({
      parts: [
        `5h limited, resets ${shortDuration(70 * MIN)}`,
        `week 31%, resets ${shortDuration(4560 * MIN)}`,
      ],
      limited: true,
    });
    const daily = list([account([window('daily', 5, null)], null)]);
    expect(rows('work-api', { list: daily })?.limits).toBeNull();
  });
});

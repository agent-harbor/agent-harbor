/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account-Limits-Dashboard AL5 — view model unit tests.
 *
 * Pure tests of `account-limits-vm.ts`: grouping, the four-group availability
 * sort, countdown formatting, held and presumed-rollover windows, freshness
 * badges, credits balances, credential expiry (reusing `expirySeverity`),
 * applying SSE updates with the clock re-based, filters, collector notes, and
 * the never-render-secret invariant. No browser, DOM or SolidJS; no mocks.
 * Every account name and device id is an invented fixture.
 */

import { describe, expect, it } from 'vitest';
import type {
  AccountCredentialFacts,
  AccountCredentialSummary,
  AccountLimitWindow,
  AccountLimits,
  AccountLimitsList,
  CredentialLimitsSummary,
} from '@agent-harbor/rest-client';

import {
  accountIdFromHash,
  accountLimitsCardHref,
  applyCredentialsUpdated,
  applyWindowUpdated,
  availabilityAt,
  collectorNote,
  compareByAvailability,
  COUNTDOWN_HORIZON_MS,
  DEFAULT_FILTERS,
  filterAccounts,
  formatAge,
  formatBalance,
  formatClockTime,
  formatResetCountdown,
  peakUsedPercentAt,
  serverNowMs,
  sortByAvailability,
  stateFromList,
  toAccountCardModel,
  toCredentialDeviceModel,
  toCredentialSummaryModel,
  toDashboardModel,
  toLimitsSummaryModel,
  toWindowMeterModel,
  windowFreshnessAt,
} from '../account-limits-vm';
import { expirySeverity } from '../credentials-vm';

// =============================================================================
// Fixtures
// =============================================================================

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
    reset_at_ms: NOW + 2 * HOUR,
    window_seconds: 18_000,
    observed_at_ms: NOW - 3 * MINUTE,
    freshness: 'fresh',
    source: 'proxy_header',
    source_detail: 'anthropic-ratelimit-unified',
    device_id: 'device-a',
    ...overrides,
  };
}

function facts(overrides: Partial<AccountCredentialFacts> = {}): AccountCredentialFacts {
  return {
    device_id: 'device-a',
    signed_in: 'signed_in',
    credential_kind: 'rotating-token',
    access_expires_at_ms: NOW + 6 * HOUR,
    refresh_expires_at_ms: null,
    issued_token_expires_at_ms: null,
    session_expires_at_ms: null,
    plan_tier: 'max',
    last_verified_at_ms: NOW - 2 * HOUR,
    last_verify_result: 'success',
    refresh_urgency: 'none',
    factors: [],
    observed_at_ms: NOW - HOUR,
    source: 'legacy_accounts_toml',
    ...overrides,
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
    limit_provider: agent === 'codex' ? 'openai-chatgpt' : 'anthropic',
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

/** An account held by a limited window until `resetAt`. */
function heldAccount(id: string, resetAt: number): AccountLimits {
  return account(
    id,
    { availability: { state: 'at', available_at_ms: resetAt, reason: null, stale: false } },
    [
      window({
        window_kind: 'weekly',
        status: 'limited',
        used_percent: 100,
        reset_at_ms: resetAt,
        freshness: 'held',
      }),
    ],
  );
}

// =============================================================================
// account-limits view model groups, sorts by availability and presumes
// rolled-over windows
// =============================================================================

describe('account-limits view model groups, sorts by availability and presumes rolled-over windows', () => {
  describe('grouping', () => {
    it('groups accounts by limit provider, labelled, accounts by id within a group', () => {
      const accounts = [
        account('codex:work-b'),
        account('claude:work-b'),
        account('codex:work-a'),
        account('claude:work-a'),
      ];
      const model = toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC);
      expect(model.groups.map(group => [group.label, group.cards.map(c => c.accountId)])).toEqual([
        ['ChatGPT / Codex', ['codex:work-a', 'codex:work-b']],
        ['Claude subscription', ['claude:work-a', 'claude:work-b']],
      ]);
      expect(model.totalAccounts).toBe(4);
      expect(model.shownAccounts).toBe(4);
      expect(model.providers).toEqual([
        { provider: 'openai-chatgpt', label: 'ChatGPT / Codex' },
        { provider: 'anthropic', label: 'Claude subscription' },
      ]);
    });

    it('lists every account flat in the availability order when sorting by availability', () => {
      const accounts = [heldAccount('claude:work-a', NOW + HOUR), account('codex:work-a')];
      const model = toDashboardModel(accounts, 'availability', DEFAULT_FILTERS, NOW, UTC);
      expect(model.groups).toHaveLength(1);
      expect(model.groups[0]!.cards.map(card => card.accountId)).toEqual([
        'codex:work-a',
        'claude:work-a',
      ]);
    });
  });

  describe('the four-group availability sort', () => {
    const freshLow = account('claude:fresh-low', {}, [window({ used_percent: 10 })]);
    const freshHigh = account('claude:fresh-high', {}, [
      window({ used_percent: 20 }),
      window({ window_kind: 'weekly', used_percent: 90 }),
    ]);
    const staleLow = account(
      'claude:stale-low',
      { availability: { state: 'now', available_at_ms: null, reason: 'stale', stale: true } },
      [window({ used_percent: 5, freshness: 'stale' })],
    );
    const soon = heldAccount('claude:held-soon', NOW + 20 * MINUTE);
    const later = heldAccount('claude:held-later', NOW + 3 * DAY);
    const signedOut = account(
      'claude:signed-out',
      {
        signed_in: 'signed_out',
        availability: {
          state: 'unknown',
          available_at_ms: null,
          reason: 'signed_out',
          stale: false,
        },
      },
      [],
    );

    it('orders available-now (by peak usage), stale, known time (earliest), then unknown', () => {
      const shuffled = [signedOut, later, staleLow, freshHigh, soon, freshLow];
      expect(sortByAvailability(shuffled, NOW).map(a => a.account_id)).toEqual([
        'claude:fresh-low',
        'claude:fresh-high',
        'claude:stale-low',
        'claude:held-soon',
        'claude:held-later',
        'claude:signed-out',
      ]);
    });

    it('uses the highest window share, never a credits balance, as the peak', () => {
      expect(peakUsedPercentAt(freshHigh, NOW)).toBe(90);
      const withCredits = account('codex:credits', {}, [
        window({ used_percent: 30 }),
        window({ window_kind: 'credits', used_percent: 99, limit_value: 50, unit: 'credits' }),
      ]);
      expect(peakUsedPercentAt(withCredits, NOW)).toBe(30);
    });

    it('breaks ties by account id, so the order is total', () => {
      const a = account('claude:a');
      const b = account('claude:b');
      expect(compareByAvailability(a, b, NOW)).toBeLessThan(0);
      expect(compareByAvailability(b, a, NOW)).toBeGreaterThan(0);
      expect(compareByAvailability(a, a, NOW)).toBe(0);
    });

    it('moves an account whose hold has passed into the available group while the page is open', () => {
      // Served as held until NOW + 20m; 21 minutes later it is available.
      const later21 = NOW + 21 * MINUTE;
      expect(availabilityAt(soon, later21)).toEqual({
        state: 'now',
        available_at_ms: null,
        reason: null,
        stale: false,
      });
      expect(sortByAvailability([later, soon], later21).map(a => a.account_id)).toEqual([
        'claude:held-soon',
        'claude:held-later',
      ]);
    });
  });

  describe('countdown formatting', () => {
    it('reads seconds, minutes, hours and days', () => {
      expect(formatResetCountdown(45 * SECOND)).toBe('45s');
      expect(formatResetCountdown(12 * MINUTE + 5 * SECOND)).toBe('12m 05s');
      expect(formatResetCountdown(4 * HOUR + 5 * MINUTE + 59 * SECOND)).toBe('4h 05m');
      expect(formatResetCountdown(3 * DAY + 4 * HOUR + 30 * MINUTE)).toBe('3d 04h');
      expect(formatResetCountdown(-5 * SECOND)).toBe('0s');
    });

    it('ticks a meter countdown as the render time advances', () => {
      const w = window({ reset_at_ms: NOW + HOUR + 12 * MINUTE });
      expect(toWindowMeterModel(w, NOW, UTC).resetLabel).toBe('resets in 1h 12m');
      expect(toWindowMeterModel(w, NOW + 13 * MINUTE, UTC).resetLabel).toBe('resets in 59m 00s');
      expect(toWindowMeterModel(w, NOW + HOUR + 11 * MINUTE + 30 * SECOND, UTC).resetLabel).toBe(
        'resets in 30s',
      );
    });

    it('formats ages and clock times', () => {
      expect(formatAge(2 * SECOND)).toBe('just now');
      expect(formatAge(12 * SECOND)).toBe('12s ago');
      expect(formatAge(3 * MINUTE)).toBe('3m ago');
      expect(formatAge(2 * HOUR)).toBe('2h ago');
      expect(formatAge(4 * DAY)).toBe('4d ago');
      expect(formatClockTime(NOW + 2 * HOUR + 5 * MINUTE, NOW, UTC.clock)).toBe('14:05');
      expect(formatClockTime(NOW + DAY, NOW, UTC.clock)).toBe('22 Oct, 12:00');
    });
  });

  describe('held and presumed rolled-over windows', () => {
    it('shows a held window as limited until its reset, however old the observation', () => {
      const held = window({
        status: 'limited',
        used_percent: 100,
        reset_at_ms: NOW + 22 * MINUTE,
        observed_at_ms: NOW - 3 * HOUR,
        freshness: 'held',
      });
      const meter = toWindowMeterModel(held, NOW, UTC);
      expect(meter.freshness).toBe('held');
      expect(meter.tone).toBe('limited');
      expect(meter.barPercent).toBe(100);
      expect(meter.percentLabel).toBe('100%');
      expect(meter.resetLabel).toBe('limited until 12:22 (in 22m 00s)');
    });

    it('presents a served rolled-over window as a presumed 0 not observed since its reset', () => {
      const rolled = window({
        used_percent: 0,
        status: 'unknown',
        reset_at_ms: NOW - 10 * MINUTE,
        observed_at_ms: NOW - 2 * HOUR,
        freshness: 'rolled_over',
      });
      const meter = toWindowMeterModel(rolled, NOW, UTC);
      expect(meter.freshness).toBe('rolled_over');
      expect(meter.tone).toBe('unknown');
      expect(meter.barPercent).toBe(0);
      expect(meter.percentLabel).toBe('0% (presumed)');
      expect(meter.resetLabel).toBe('reset 11:50 — not observed since');
      expect(meter.usedLabel).toBeNull();
    });

    it('rolls a held window over on the client once its reset passes', () => {
      const held = window({
        status: 'limited',
        used_percent: 100,
        used: 50,
        limit_value: 50,
        unit: 'messages',
        reset_at_ms: NOW + MINUTE,
        observed_at_ms: NOW - HOUR,
        freshness: 'held',
      });
      expect(windowFreshnessAt(held, NOW)).toBe('held');
      expect(toWindowMeterModel(held, NOW, UTC).usedLabel).toBe('50 / 50 messages');
      const after = toWindowMeterModel(held, NOW + 2 * MINUTE, UTC);
      expect(after.freshness).toBe('rolled_over');
      expect(after.percentLabel).toBe('0% (presumed)');
      expect(after.tone).toBe('unknown');
      expect(after.usedLabel).toBeNull();
    });

    it('does not roll over a window observed after its reset time', () => {
      const w = window({ reset_at_ms: NOW - HOUR, observed_at_ms: NOW - MINUTE });
      expect(windowFreshnessAt(w, NOW)).toBe('fresh');
    });
  });

  describe('freshness badges and provenance', () => {
    it('reports the newest observation’s source, age, device and freshness', () => {
      const card = toAccountCardModel(
        account('claude:work-a', {}, [
          window({ observed_at_ms: NOW - 2 * HOUR, source: 'provider_api', device_id: 'device-b' }),
          window({ window_kind: 'weekly', observed_at_ms: NOW - 3 * MINUTE }),
        ]),
        NOW,
        UTC,
      );
      expect(card.provenance).toEqual({
        source: 'proxy',
        age: '3m ago',
        freshness: 'fresh',
        freshnessLabel: 'fresh',
        deviceId: 'device-a',
      });
    });

    it('marks a stale newest observation stale', () => {
      const card = toAccountCardModel(
        account(
          'claude:work-a',
          { availability: { state: 'now', available_at_ms: null, reason: 'stale', stale: true } },
          [window({ observed_at_ms: NOW - 2 * HOUR, freshness: 'stale', source: 'agent_output' })],
        ),
        NOW,
        UTC,
      );
      expect(card.provenance?.freshness).toBe('stale');
      expect(card.provenance?.freshnessLabel).toBe('stale');
      expect(card.provenance?.source).toBe('agent output');
      expect(card.availability).toEqual({
        state: 'now',
        label: 'Available now (stale)',
        tone: 'unknown',
        stale: true,
      });
    });

    it('badges a held newest observation held, however old, never stale', () => {
      const card = toAccountCardModel(heldAccount('claude:held', NOW + HOUR), NOW, UTC);
      // The fixture's held window was observed 3 minutes ago; make it old.
      const old = toAccountCardModel(
        {
          ...heldAccount('claude:held', NOW + HOUR),
          windows: [
            window({
              window_kind: 'weekly',
              status: 'limited',
              used_percent: 100,
              reset_at_ms: NOW + HOUR,
              observed_at_ms: NOW - 3 * DAY,
              freshness: 'held',
            }),
          ],
        },
        NOW,
        UTC,
      );
      for (const model of [card, old]) {
        expect(model.provenance?.freshness).toBe('held');
        expect(model.provenance?.freshnessLabel).toBe('held');
      }
      expect(old.provenance?.age).toBe('3d ago');
    });
    it('labels availability now, at a time and unknown with the reason', () => {
      expect(toAccountCardModel(account('claude:a'), NOW, UTC).availability.label).toBe(
        'Available now',
      );
      expect(
        toAccountCardModel(heldAccount('claude:b', NOW + 22 * MINUTE), NOW, UTC).availability,
      ).toEqual({ state: 'at', label: 'Available in 22m 00s', tone: 'limited', stale: false });
      const signedOut = account(
        'claude:c',
        {
          signed_in: 'signed_out',
          availability: {
            state: 'unknown',
            available_at_ms: null,
            reason: 'signed_out',
            stale: false,
          },
        },
        [],
      );
      expect(toAccountCardModel(signedOut, NOW, UTC).availability.label).toBe(
        'Unknown (signed out)',
      );
    });
  });

  describe('credits, no-source and no-observation states', () => {
    it('renders a credits window as a balance, never a percent meter', () => {
      const credits = window({
        window_kind: 'credits',
        used_percent: 72,
        limit_value: 50,
        unit: 'credits',
        reset_at_ms: null,
      });
      const meter = toWindowMeterModel(credits, NOW, UTC);
      expect(meter.display).toBe('balance');
      expect(meter.balanceLabel).toBe('50.00 credits');
      expect(meter.barPercent).toBeNull();
      expect(meter.percentLabel).toBe('');
      expect(meter.resetLabel).toBeNull();
      expect(
        formatBalance(window({ window_kind: 'credits', limit_value: 12.5, unit: 'usd' })),
      ).toBe('12.50 USD');
      expect(
        formatBalance(window({ window_kind: 'credits', limit_value: null, label: 'unlimited' })),
      ).toBe('unlimited');
      expect(formatBalance(window({ window_kind: 'credits', limit_value: null }))).toBe('unknown');
    });

    it('orders meters 5-hour, weekly, scoped weekly, then the credits balance', () => {
      const card = toAccountCardModel(
        account('codex:work-a', {}, [
          window({ window_kind: 'credits', limit_value: 5, unit: 'credits' }),
          window({ window_kind: 'weekly', scope: 'opus' }),
          window({ window_kind: 'weekly' }),
          window({ window_kind: 'rolling_5h' }),
        ]),
        NOW,
        UTC,
      );
      expect(card.meters.map(meter => meter.label)).toEqual([
        '5-hour',
        'Weekly',
        'Weekly · opus',
        'Credits',
      ]);
    });

    it('shows "no limit source" as a state, and an observed-nothing account as such', () => {
      const noSource = account(
        'opencode:work-a',
        {
          limit_provider: 'unknown',
          no_limit_source: true,
          availability: {
            state: 'unknown',
            available_at_ms: null,
            reason: 'no_source',
            stale: false,
          },
        },
        [],
      );
      const card = toAccountCardModel(noSource, NOW, UTC);
      expect(card.noLimitSource).toBe(true);
      expect(card.noObservations).toBe(false);
      expect(card.availability.label).toBe('Unknown (no limit source)');

      const unobserved = account(
        'claude:work-c',
        {
          availability: {
            state: 'unknown',
            available_at_ms: null,
            reason: 'no_source',
            stale: false,
          },
        },
        [],
      );
      const unobservedCard = toAccountCardModel(unobserved, NOW, UTC);
      expect(unobservedCard.noLimitSource).toBe(false);
      expect(unobservedCard.noObservations).toBe(true);
      // AL4b: a readable source with nothing observed yet is "No data yet",
      // the CLI's wording; "Unknown" is kept for providers with no source.
      expect(unobservedCard.availability.label).toBe('No data yet');
      expect(unobservedCard.availability.tone).toBe('unknown');
      expect(unobservedCard.provenance).toBeNull();
    });
  });

  describe('credential expiry reuses expirySeverity', () => {
    it('lists each stated expiry with the Credentials page severity', () => {
      const card = toAccountCardModel(
        account('claude:work-a', {
          credentials: [
            facts({
              access_expires_at_ms: NOW + 30 * MINUTE,
              issued_token_expires_at_ms: NOW + 20 * HOUR,
              session_expires_at_ms: NOW - HOUR,
            }),
          ],
        }),
        NOW,
        UTC,
      );
      const rows = card.credential!.expiries;
      expect(rows.map(row => [row.label, row.value, row.severity])).toEqual([
        ['Access token', 'in 30m', 'critical'],
        ['Refresh token', 'not stated', 'ok'],
        ['Issued token', 'in 20h', 'warn'],
        ['Browser session', 'Expired', 'critical'],
      ]);
      // The same rule the Credentials page uses, not a copy of it.
      for (const [row, at] of [
        [rows[0]!, NOW + 30 * MINUTE],
        [rows[2]!, NOW + 20 * HOUR],
        [rows[3]!, NOW - HOUR],
      ] as const) {
        expect(row.severity).toBe(expirySeverity(new Date(at).toISOString(), new Date(NOW)));
      }
      expect(card.credential!.signedInLabel).toBe('Signed in');
      // No server summary: the stored kind's coarse label, in the CLI's words.
      expect(card.credential!.kindLabel).toBe('OAuth');
      expect(card.credentialSummary).toBeNull();
      expect(card.credential!.planTier).toBe('max');
      expect(card.credential!.lastVerifiedLabel).toBe('2h ago (success)');
    });

    it('shows the newest device first and collapses the others', () => {
      const card = toAccountCardModel(
        account('claude:work-a', {
          credentials: [
            facts({ device_id: 'device-old', observed_at_ms: NOW - 3 * HOUR }),
            facts({ device_id: 'device-new', observed_at_ms: NOW - MINUTE }),
          ],
        }),
        NOW,
        UTC,
      );
      expect(card.credential!.deviceId).toBe('device-new');
      expect(card.otherDevices.map(device => device.deviceId)).toEqual(['device-old']);
    });

    it('omits expiries nobody stated, and has no credential before facts exist', () => {
      const card = toAccountCardModel(
        account('claude:work-a', {
          credentials: [facts({ credential_kind: 'static-key', access_expires_at_ms: null })],
        }),
        NOW,
        UTC,
      );
      expect(card.credential!.expiries).toEqual([]);
      expect(toAccountCardModel(account('claude:work-b'), NOW, UTC).credential).toBeNull();
    });
  });

  describe('SSE updates re-base the clock and apply in place', () => {
    const list: AccountLimitsList = {
      now_ms: NOW,
      accounts: [account('claude:work-a'), account('codex:work-a')],
    };

    it('records the server clock offset from the list', () => {
      // This browser's clock runs 5 s behind the server's.
      const state = stateFromList(list, NOW - 5 * SECOND);
      expect(serverNowMs(state, NOW - 5 * SECOND)).toBe(NOW);
      expect(serverNowMs(state, NOW + 10 * SECOND)).toBe(NOW + 15 * SECOND);
    });

    it('replaces a window, takes the new availability and re-bases on the event', () => {
      const state = stateFromList(list, NOW);
      const updated = window({
        status: 'limited',
        used_percent: 100,
        reset_at_ms: NOW + 3 * HOUR,
        freshness: 'held',
        observed_at_ms: NOW + MINUTE,
      });
      const result = applyWindowUpdated(
        state,
        {
          account_id: 'claude:work-a',
          availability: {
            state: 'at',
            available_at_ms: NOW + 3 * HOUR,
            reason: null,
            stale: false,
          },
          window: updated,
          now_ms: NOW + MINUTE,
        },
        NOW + MINUTE - 2 * SECOND,
      );
      expect(result.applied).toBe(true);
      const accountA = result.state.accounts.find(a => a.account_id === 'claude:work-a')!;
      expect(accountA.windows).toEqual([updated]);
      expect(accountA.availability.state).toBe('at');
      expect(result.state.clockOffsetMs).toBe(2 * SECOND);
      // The input state is not modified.
      expect(state.accounts[0]!.windows[0]!.status).toBe('ok');
      // The account re-sorts behind the available one.
      expect(
        sortByAvailability(result.state.accounts, NOW + MINUTE).map(a => a.account_id),
      ).toEqual(['codex:work-a', 'claude:work-a']);
    });

    it('adds a window the account did not have', () => {
      const weekly = window({ window_kind: 'weekly' });
      const result = applyWindowUpdated(
        stateFromList(list, NOW),
        {
          account_id: 'codex:work-a',
          availability: list.accounts[1]!.availability,
          window: weekly,
          now_ms: NOW,
        },
        NOW,
      );
      expect(result.state.accounts[1]!.windows.map(w => `${w.window_kind}:${w.scope}`)).toEqual([
        'rolling_5h:',
        'weekly:',
      ]);
    });

    it('reports an update for an account the list does not hold, so the page re-reads', () => {
      const state = stateFromList(list, NOW);
      const result = applyWindowUpdated(
        state,
        {
          account_id: 'claude:new-account',
          availability: list.accounts[0]!.availability,
          window: window(),
          now_ms: NOW,
        },
        NOW,
      );
      expect(result.applied).toBe(false);
      expect(result.state).toBe(state);
    });

    it('applies credentials_updated to the account', () => {
      const result = applyCredentialsUpdated(
        stateFromList(list, NOW),
        {
          account_id: 'claude:work-a',
          signed_in: 'signed_out',
          plan_tier: 'pro',
          availability: {
            state: 'unknown',
            available_at_ms: null,
            reason: 'signed_out',
            stale: false,
          },
          credentials: [facts({ signed_in: 'signed_out' })],
          now_ms: NOW,
        },
        NOW,
      );
      expect(result.applied).toBe(true);
      const updated = result.state.accounts[0]!;
      expect(updated.signed_in).toBe('signed_out');
      expect(updated.plan_tier).toBe('pro');
      expect(updated.credentials).toHaveLength(1);
      expect(toAccountCardModel(updated, NOW, UTC).availability.label).toBe('Unknown (signed out)');
    });
  });

  describe('filters', () => {
    const available = account('claude:available');
    const held = heldAccount('claude:held', NOW + HOUR);
    const limitedUnknown = account(
      'claude:limited-unknown',
      {
        availability: {
          state: 'unknown',
          available_at_ms: null,
          reason: 'limited_reset_unknown',
          stale: false,
        },
      },
      [window({ status: 'limited', reset_at_ms: null })],
    );
    const signedOut = account(
      'claude:signed-out',
      {
        signed_in: 'invalid',
        availability: { state: 'unknown', available_at_ms: null, reason: 'invalid', stale: false },
      },
      [],
    );
    const stale = account(
      'codex:stale',
      { availability: { state: 'now', available_at_ms: null, reason: 'stale', stale: true } },
      [window({ freshness: 'stale' })],
    );
    const all = [available, held, limitedUnknown, signedOut, stale];
    const ids = (state: (typeof DEFAULT_FILTERS)['state'], provider = 'all') =>
      filterAccounts(all, { provider, state }, NOW).map(a => a.account_id);

    it('filters by state', () => {
      expect(ids('all')).toHaveLength(5);
      expect(ids('available')).toEqual(['claude:available', 'codex:stale']);
      expect(ids('limited')).toEqual(['claude:held', 'claude:limited-unknown']);
      expect(ids('signed_out')).toEqual(['claude:signed-out']);
      expect(ids('stale')).toEqual(['codex:stale']);
    });

    it('filters by provider, and counts shown and total accounts', () => {
      expect(ids('all', 'openai-chatgpt')).toEqual(['codex:stale']);
      const model = toDashboardModel(
        all,
        'provider',
        { provider: 'anthropic', state: 'all' },
        NOW,
        UTC,
      );
      expect(model.shownAccounts).toBe(4);
      expect(model.totalAccounts).toBe(5);
    });
  });

  describe('collector notes', () => {
    it('notes a backoff, a drift and other failures, and nothing for a healthy collector', () => {
      const base = {
        collector: 'anthropic.oauth_usage',
        last_success_at_ms: NOW - HOUR,
        next_due_at_ms: NOW + HOUR,
      };
      expect(
        collectorNote(
          { ...base, last_outcome: 'throttled', backoff_until_ms: NOW + 2 * HOUR + 20 * MINUTE },
          NOW,
          UTC.clock,
        ),
      ).toBe('Backoff until 14:20 (provider throttled)');
      expect(
        collectorNote({ ...base, last_outcome: 'drift', backoff_until_ms: null }, NOW, UTC.clock),
      ).toBe('Collector needs update (drift)');
      expect(
        collectorNote({ ...base, last_outcome: 'signed_out', backoff_until_ms: null }, NOW),
      ).toBe('Collector: signed out');
      expect(
        collectorNote({ ...base, last_outcome: 'ok', backoff_until_ms: null }, NOW),
      ).toBeNull();
      // A backoff that has passed is no longer noted.
      expect(
        collectorNote({ ...base, last_outcome: 'ok', backoff_until_ms: NOW - MINUTE }, NOW),
      ).toBeNull();
    });
  });
});

// =============================================================================
// account-limits view model never renders secret-looking fields
// =============================================================================

describe('account-limits view model never renders secret-looking fields', () => {
  it('drops token, cookie and seed fields at every level of the wire object', () => {
    // Invented secret byte strings; none may reach the render model.
    const SECRETS = {
      token: 'invented-access-token-7f3a9c',
      cookie: 'invented-session-cookie-b21d',
      seed: 'invented-totp-seed-JBSWY3DPEHPK',
      refresh: 'invented-refresh-token-c0ffee',
      apiKey: 'invented-api-key-sk-0000',
    };
    const pollute = <T extends object>(value: T): T =>
      ({
        ...value,
        token: SECRETS.token,
        access_token: SECRETS.token,
        refresh_token: SECRETS.refresh,
        cookie: SECRETS.cookie,
        cookies: [{ name: 'session', value: SECRETS.cookie }],
        seed: SECRETS.seed,
        totp_seed: SECRETS.seed,
        api_key: SECRETS.apiKey,
        secret: SECRETS.apiKey,
      }) as T;

    const polluted = pollute(
      account(
        'claude:work-a',
        {
          credentials: [
            pollute(
              facts({
                factors: [
                  pollute({ kind: 'totp', label: 'authenticator', enrolled_at: NOW - DAY }),
                ],
              }),
            ),
          ],
          collectors: [
            pollute({
              collector: 'anthropic.oauth_usage',
              last_outcome: 'throttled',
              last_success_at_ms: null,
              next_due_at_ms: null,
              backoff_until_ms: NOW + HOUR,
            }),
          ],
        },
        [pollute(window()), pollute(window({ window_kind: 'credits', limit_value: 3 }))],
      ),
    );

    const card = toAccountCardModel(polluted, NOW, UTC);
    const dashboard = toDashboardModel([polluted], 'provider', DEFAULT_FILTERS, NOW, UTC);
    for (const rendered of [JSON.stringify(card), JSON.stringify(dashboard)]) {
      for (const secret of Object.values(SECRETS)) {
        expect(rendered).not.toContain(secret);
      }
      // No key of the render model is named like secret material either.
      expect(rendered).not.toMatch(
        /"(token|access_token|refresh_token|cookie|cookies|seed|totp_seed|api_key|secret)"/,
      );
    }
    // The projection still carries the legitimate fields.
    expect(card.credential!.factors).toEqual([
      { kindLabel: 'Authenticator (TOTP)', label: 'authenticator', enrolledLabel: '2026-10-20' },
    ]);
    expect(card.collectorNotes).toEqual(['Backoff until 13:00 (provider throttled)']);
  });
});

// =============================================================================
// The Credentials page's limits summary and its link (AL7)
// =============================================================================

describe('account-limits view model summarizes an account for the Credentials page', () => {
  const summary = (overrides: Partial<CredentialLimitsSummary> = {}): CredentialLimitsSummary => ({
    account_id: 'claude:work-a',
    availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
    worst_window: window({ window_kind: 'weekly', used_percent: 85, status: 'warning' }),
    no_limit_source: false,
    ...overrides,
  });

  it('links to the account card and reads the id back from the hash', () => {
    expect(accountLimitsCardHref('claude:work-a')).toBe('/portal/account-limits#claude%3Awork-a');
    expect(accountLimitsCardHref('codex:a b/c#d')).toBe(
      '/portal/account-limits#codex%3Aa%20b%2Fc%23d',
    );
    expect(accountIdFromHash('#claude%3Awork-a')).toBe('claude:work-a');
    expect(accountIdFromHash('#claude:work-a')).toBe('claude:work-a');
    expect(accountIdFromHash('#codex%3Aa%20b%2Fc%23d')).toBe('codex:a b/c#d');
    expect(accountIdFromHash('')).toBeNull();
    expect(accountIdFromHash('#')).toBeNull();
    expect(accountIdFromHash('#%E0%A4%A')).toBeNull();
  });

  it('uses the dashboard wording for the availability and the worst window', () => {
    const now = toLimitsSummaryModel(summary(), NOW, UTC);
    expect(now.href).toBe('/portal/account-limits#claude%3Awork-a');
    expect(now.availability).toEqual({
      state: 'now',
      label: 'Available now',
      tone: 'ok',
      stale: false,
    });
    expect(now.worstWindow).toEqual({
      label: 'Weekly',
      percentLabel: '85%',
      tone: 'warning',
      resetLabel: 'resets in 2h 00m',
    });

    const held = toLimitsSummaryModel(
      summary({
        availability: {
          state: 'at',
          available_at_ms: NOW + 30 * MINUTE,
          reason: null,
          stale: false,
        },
        worst_window: window({
          status: 'limited',
          used_percent: 100,
          freshness: 'held',
          reset_at_ms: NOW + 30 * MINUTE,
        }),
      }),
      NOW,
      UTC,
    );
    expect(held.availability.label).toBe('Available in 30m 00s');
    expect(held.availability.tone).toBe('limited');
    expect(held.worstWindow?.tone).toBe('limited');
    // Once the reset passes, the account is available again without a reload.
    const later = toLimitsSummaryModel(
      summary({
        availability: {
          state: 'at',
          available_at_ms: NOW + 30 * MINUTE,
          reason: null,
          stale: false,
        },
      }),
      NOW + 31 * MINUTE,
      UTC,
    );
    expect(later.availability.label).toBe('Available now');

    const noSource = toLimitsSummaryModel(
      summary({
        account_id: 'gemini:api-key',
        availability: {
          state: 'unknown',
          available_at_ms: null,
          reason: 'no_source',
          stale: false,
        },
        worst_window: null,
        no_limit_source: true,
      }),
      NOW,
      UTC,
    );
    expect(noSource.availability.label).toBe('Unknown (no limit source)');
    expect(noSource.worstWindow).toBeNull();
  });

  it('never carries a field of the wire object it does not name', () => {
    const polluted = {
      ...summary(),
      token: 'invented-access-token-al7',
      worst_window: { ...window(), cookie: 'invented-cookie-al7' },
    } as unknown as CredentialLimitsSummary;
    const rendered = JSON.stringify(toLimitsSummaryModel(polluted, NOW, UTC));
    expect(rendered).not.toContain('invented-access-token-al7');
    expect(rendered).not.toContain('invented-cookie-al7');
  });
});

// =============================================================================
// AL4b: the credential summary in the CLI's words
// =============================================================================

function summary(overrides: Partial<AccountCredentialSummary> = {}): AccountCredentialSummary {
  return {
    agent_credential: { kind: 'setup_token', label: 'setup token', device_id: 'device-a' },
    soft: { present: true, expires_at_ms: NOW + 9 * DAY + 4 * HOUR, device_id: 'device-a' },
    hard: { factor_kinds: ['totp', 'passkey'], factor_count: 2 },
    plan_tier_source: null,
    ...overrides,
  };
}

describe('account-limits view model names credentials as the CLI does (AL4b)', () => {
  it('draws the soft session and the hard factors of the server summary', () => {
    expect(toCredentialSummaryModel(summary(), NOW)).toEqual({
      agentLabel: 'Setup token',
      softLabel: 'session 9d',
      hardLabel: 'TOTP + passkey',
    });
    expect(
      toCredentialSummaryModel(
        summary({
          agent_credential: { kind: 'oauth', label: 'OAuth', device_id: 'device-a' },
          soft: { present: true, expires_at_ms: NOW - MINUTE, device_id: 'device-a' },
          hard: { factor_kinds: ['email', 'hardware-key'], factor_count: 2 },
        }),
        NOW,
      ),
    ).toEqual({
      agentLabel: 'OAuth',
      softLabel: 'session expired',
      hardLabel: 'email + hardware-key',
    });
    expect(
      toCredentialSummaryModel(
        summary({
          agent_credential: { kind: null, label: null, device_id: null },
          soft: { present: false, expires_at_ms: null, device_id: null },
          hard: { factor_kinds: [], factor_count: 0 },
        }),
        NOW,
      ),
    ).toEqual({ agentLabel: null, softLabel: 'none', hardLabel: 'none enrolled' });
    expect(
      toCredentialSummaryModel(
        summary({ soft: { present: true, expires_at_ms: null, device_id: 'device-b' } }),
        NOW,
      ).softLabel,
    ).toBe('session');
  });

  it('does not count down an expiry more than a year ahead (the CLI horizon)', () => {
    // 2100-01-01 00:00 UTC: an access token "expiring" there is implausible.
    const YEAR_2100_MS = 4_102_444_800_000;
    const device = toCredentialDeviceModel(
      facts({
        credential_kind: 'rotating-token',
        access_expires_at_ms: YEAR_2100_MS,
        refresh_expires_at_ms: NOW + 2 * 365 * DAY,
        session_expires_at_ms: null,
      }),
      NOW,
    );
    const byKind = Object.fromEntries(device.expiries.map(row => [row.kind, row]));
    expect(byKind.access).toMatchObject({ value: 'Implausible (2100-01-01)', severity: 'warn' });
    expect(byKind.refresh).toMatchObject({ value: 'in >1y', severity: 'ok' });
    // Exactly at the horizon it is still a countdown.
    const atHorizon = toCredentialDeviceModel(
      facts({ access_expires_at_ms: NOW + COUNTDOWN_HORIZON_MS }),
      NOW,
    );
    expect(atHorizon.expiries.find(row => row.kind === 'access')!.value).toBe('in 365d');
    expect(
      toCredentialSummaryModel(
        summary({ soft: { present: true, expires_at_ms: NOW + 399 * DAY, device_id: 'd' } }),
        NOW,
      ).softLabel,
    ).toBe('session >1y');
  });

  it("labels the summary's device with the summary's label and others coarsely", () => {
    const card = toAccountCardModel(
      account('claude:work-a', {
        credential_summary: summary(),
        credentials: [
          facts({
            device_id: 'device-a',
            credential_kind: 'long-lived-issued-token',
            observed_at_ms: NOW - MINUTE,
          }),
          facts({
            device_id: 'device-b',
            credential_kind: 'static-key',
            observed_at_ms: NOW - HOUR,
          }),
        ],
      }),
      NOW,
      UTC,
    );
    expect(card.credential!.kindLabel).toBe('Setup token');
    expect(card.otherDevices[0]!.kindLabel).toBe('API key');
    expect(card.credentialSummary).toEqual({
      agentLabel: 'Setup token',
      softLabel: 'session 9d',
      hardLabel: 'TOTP + passkey',
    });
  });

  it('replaces the summary on credentials_updated and drops it when the event has none', () => {
    const list: AccountLimitsList = {
      now_ms: NOW,
      accounts: [account('claude:work-a', { credential_summary: summary() })],
    };
    const update = {
      account_id: 'claude:work-a',
      signed_in: 'signed_in',
      plan_tier: null,
      availability: list.accounts[0]!.availability,
      credentials: [facts()],
      now_ms: NOW,
    };
    const replaced = applyCredentialsUpdated(
      stateFromList(list, NOW),
      {
        ...update,
        credential_summary: summary({
          hard: { factor_kinds: ['totp'], factor_count: 1 },
        }),
      },
      NOW,
    );
    expect(replaced.state.accounts[0]!.credential_summary!.hard.factor_kinds).toEqual(['totp']);
    const dropped = applyCredentialsUpdated(stateFromList(list, NOW), update, NOW);
    expect(dropped.state.accounts[0]!.credential_summary).toBeUndefined();
    expect(toAccountCardModel(dropped.state.accounts[0]!, NOW, UTC).credentialSummary).toBeNull();
  });
});

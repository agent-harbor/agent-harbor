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
 * the never-render-secret invariant, and (AL11b) the manual-refresh states, the
 * Refresh button and its plain-language outcomes. No browser, DOM or SolidJS; no mocks.
 * Every account name and device id is an invented fixture.
 */

import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { describe, expect, it } from 'vitest';
import type {
  AccountCredentialFacts,
  AccountFiveHourLimit,
  AccountCredentialSummary,
  AccountLatestBinding,
  AccountLimitWindow,
  AccountLimits,
  AccountLimitsList,
  AccountLastRefresh,
  AccountLimitsRefreshFinished,
  AccountLimitsView,
  CredentialLimitsSummary,
} from '@agent-harbor/rest-client';

import {
  accountGuidance,
  applyDeviceStatus,
  applyRefreshPushed,
  applyView,
  toPushLine,
  toViewLine,
  toSubscriptionModel,
  accountIdFromHash,
  accountLimitsCardHref,
  applyCredentialsUpdated,
  applyRefreshActivityFinished,
  applyRefreshActivityStarted,
  applyRefreshFinished,
  applyRefreshRecorded,
  applyRefreshStarted,
  applySyncStatus,
  applyWindowUpdated,
  availabilityAt,
  collectorNote,
  compareByAvailability,
  COUNTDOWN_HORIZON_MS,
  DEFAULT_FILTERS,
  DEFAULT_SORT,
  filterAccounts,
  formatAge,
  formatBalance,
  formatClockTime,
  formatCompactDuration,
  formatFriendlyDate,
  limitEtaOf,
  limitEtasOf,
  fiveHourLimitNote,
  isFiveHourLimitMarker,
  shownWindows,
  NO_FIVE_HOUR_CAP_LABEL,
  NO_FIVE_HOUR_CAP_TITLE,
  pacingLabel,
  nearestResetAtMs,
  pacingOf,
  depletionKeyOf,
  compareDepleted,
  parseSortPreference,
  formatResetCountdown,
  peakUsedPercentAt,
  providerHasBankableResets,
  providerLabel,
  providerMark,
  REFRESH_RESULT_TIMEOUT_MS,
  refreshAccepted,
  refreshFailed,
  refreshFailureMessage,
  refreshRefused,
  refreshRequested,
  RESET_CREDITS_EXPIRY_SCOPE,
  RESET_CREDITS_SCOPE,
  type RefreshStates,
  serverNowMs,
  SORT_OPTIONS,
  SORT_STORAGE_KEY,
  sortAccounts,
  sortByAvailability,
  stateFromList,
  toAccountCardModel,
  toCredentialDeviceModel,
  toCredentialSummaryModel,
  toDashboardModel,
  toPendingDashboardModel,
  toLimitBarModel,
  toLimitEtaModel,
  toLimitsSummaryModel,
  toRowRefreshNote,
  toRefreshAllModel,
  toRefreshButtonModel,
  toSyncLine,
  toWindowMeterModel,
  windowFreshnessAt,
  DAYS_TO_RESET_BUCKETS,
  daysToResetBucket,
  formatDaysToReset,
  toExpiryModel,
  weeklyExpiryOf,
  ORDERING_DECIDED_LABEL,
} from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';
import { expirySeverity } from '@agent-harbor/webui-shared/viewmodel/credentials-vm';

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

    // AL-INVALID-FIX: `-overage-status: rejected` on a 200, with no share and
    // no reset, says extra usage is not available; it is no limited meter.
    it('shows a rejected overage as extra usage not available', () => {
      const rejected = window({
        window_kind: 'overage',
        label: 'overage',
        used_percent: null,
        status: 'limited',
        reset_at_ms: null,
        window_seconds: null,
      });
      const meter = toWindowMeterModel(rejected, NOW, UTC);
      expect(meter.label).toBe('Extension usage');
      expect(meter.percentLabel).toBe('not available');
      expect(meter.tone).toBe('unknown');
      expect(meter.barPercent).toBeNull();
      expect(meter.resetLabel).toBeNull();
      const open = toWindowMeterModel(
        window({ window_kind: 'overage', used_percent: 10, status: 'ok', reset_at_ms: null }),
        NOW,
        UTC,
      );
      expect(open.percentLabel).toBe('10%');
      expect(open.tone).toBe('ok');
    });

    it('formats ages and clock times', () => {
      expect(formatAge(2 * SECOND)).toBe('just now');
      expect(formatAge(12 * SECOND)).toBe('12s ago');
      expect(formatAge(3 * MINUTE)).toBe('3m ago');
      expect(formatAge(2 * HOUR)).toBe('2h ago');
      expect(formatAge(4 * DAY)).toBe('4d ago');
      expect(formatClockTime(NOW + 2 * HOUR + 5 * MINUTE, NOW, UTC.clock)).toBe('14:05');
      // AL44: within six days the weekday, beyond them the date, and the year
      // only when it is not the current one.
      expect(formatClockTime(NOW + DAY, NOW, UTC.clock)).toBe('Thu 12:00');
      expect(formatClockTime(NOW + 8 * DAY, NOW, UTC.clock)).toBe('29 Oct, 12:00');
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

    it('presents a served rolled-over window by its reset alone, not observed since (AL51)', () => {
      const rolled = window({
        used_percent: 0,
        status: 'unknown',
        reset_at_ms: NOW - 10 * MINUTE,
        observed_at_ms: NOW - 2 * HOUR,
        freshness: 'rolled_over',
      });
      const meter = toWindowMeterModel(rolled, NOW, UTC);
      expect(meter.freshness).toBe('rolled_over');
      expect(meter.display).toBe('reset');
      expect(meter.tone).toBe('unknown');
      expect(meter.barPercent).toBeNull();
      expect(meter.percentLabel).toBe('');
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
      expect(after.display).toBe('reset');
      expect(after.percentLabel).toBe('');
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
        observedAt: '11:57',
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

    it('names the primary collector a fallback keeps disagreeing with (AL23)', () => {
      const fallback = {
        collector: 'agent_screen',
        last_outcome: 'ok',
        last_success_at_ms: NOW - HOUR,
        next_due_at_ms: null,
        backoff_until_ms: null,
        last_exercise_outcome: 'disagree',
        last_exercise_at_ms: NOW - MINUTE,
      };
      // Fewer than three disagreements in a row: the server omits the field.
      expect(collectorNote(fallback, NOW)).toBeNull();
      expect(collectorNote({ ...fallback, disagrees_with: 'anthropic.oauth_usage' }, NOW)).toBe(
        'agent_screen: disagrees with anthropic.oauth_usage',
      );
      expect(collectorNote({ ...fallback, disagrees_with: null }, NOW)).toBeNull();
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
      // AL44: a friendly local date, never the raw ISO date.
      { kindLabel: 'Authenticator (TOTP)', label: 'authenticator', enrolledLabel: '20 Oct' },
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
      null,
      UTC.clock,
    );
    const byKind = Object.fromEntries(device.expiries.map(row => [row.kind, row]));
    // AL44: a friendly date with its year, never the raw ISO date.
    expect(byKind['access']).toMatchObject({ value: 'Implausible (1 Jan 2100)', severity: 'warn' });
    expect(byKind['refresh']).toMatchObject({ value: 'in >1y', severity: 'ok' });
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

// =============================================================================
// Manual refresh (AL11b)
// =============================================================================

describe('account-limits view model tracks a manual refresh (AL11b)', () => {
  const WORK_A = 'claude:work-a';
  const finished = (overrides: Partial<AccountLimitsRefreshFinished> = {}) => ({
    refresh_id: 'r-1',
    account_id: WORK_A,
    outcome: 'ok',
    windows: 3,
    now_ms: NOW + 2 * SECOND,
    ...overrides,
  });
  const button = (states: RefreshStates, at = NOW, target = account(WORK_A)) =>
    toRefreshButtonModel(target, states[target.account_id], at, UTC.clock);

  it('is idle and named after its account before any refresh', () => {
    expect(button({})).toEqual({
      label: 'Refresh',
      ariaLabel: 'Refresh limits of work-a (claude)',
      disabled: false,
      busy: false,
      status: null,
      tone: null,
    });
  });

  it('runs from the request to refresh_finished, then shows the outcome', () => {
    let states = refreshRequested({}, WORK_A, NOW);
    expect(button(states)).toMatchObject({
      label: 'Refreshing…',
      disabled: true,
      busy: true,
      status: 'Refreshing…',
      tone: 'progress',
    });
    states = refreshAccepted(states, { refresh_id: 'r-1', accounts: [WORK_A] }, NOW + 50);
    expect(states[WORK_A]).toEqual({ phase: 'running', refreshId: 'r-1', sinceMs: NOW });
    states = applyRefreshStarted(states, {
      refresh_id: 'r-1',
      account_id: WORK_A,
      now_ms: NOW + SECOND,
    });
    // AL44: the account's own start ends its queueing, and its result timeout
    // runs from that start.
    expect(states[WORK_A]).toEqual({
      phase: 'running',
      refreshId: 'r-1',
      sinceMs: NOW + SECOND,
      started: true,
    });
    expect(button(states, NOW + SECOND).disabled).toBe(true);
    states = applyRefreshFinished(states, finished());
    expect(button(states, NOW + 3 * SECOND)).toEqual({
      label: 'Refresh',
      ariaLabel: 'Refresh limits of work-a (claude)',
      disabled: false,
      busy: false,
      status: 'Refreshed from the provider API (3 windows)',
      tone: 'ok',
    });
    expect(
      button(applyRefreshFinished(states, finished({ windows: 1 })), NOW + 3 * SECOND).status,
    ).toBe('Refreshed from the provider API (1 window)');
  });

  it('keeps the outcome when refresh_finished beats the 202 of the same refresh', () => {
    let states = refreshRequested({}, WORK_A, NOW);
    states = applyRefreshStarted(states, { refresh_id: 'r-1', account_id: WORK_A, now_ms: NOW });
    states = applyRefreshFinished(states, finished());
    states = refreshAccepted(states, { refresh_id: 'r-1', accounts: [WORK_A] }, NOW + 5 * SECOND);
    expect(states[WORK_A]!.phase).toBe('finished');
    expect(button(states, NOW + 5 * SECOND).disabled).toBe(false);
    // A newer refresh's acceptance does replace it.
    states = refreshAccepted(states, { refresh_id: 'r-2', accounts: [WORK_A] }, NOW + 6 * SECOND);
    expect(states[WORK_A]).toEqual({
      phase: 'running',
      refreshId: 'r-2',
      sinceMs: NOW + 6 * SECOND,
    });
  });

  it("follows a refresh another client started (the CLI's, or Refresh all)", () => {
    const states = applyRefreshStarted({}, { refresh_id: 'cli', account_id: WORK_A, now_ms: NOW });
    expect(button(states)).toMatchObject({ disabled: true, busy: true });
    expect(
      button(applyRefreshFinished(states, finished({ refresh_id: 'cli', outcome: 'no_collector' })))
        .status,
    ).toBe('No refresh source yet for this account');
  });

  it('shows a 409 backoff with the time it ends and waits until then', () => {
    const until = NOW + 2 * HOUR + 32 * MINUTE; // 14:32 UTC
    const states = refreshRefused({}, WORK_A, { reason: 'backoff', until_ms: until }, NOW);
    expect(button(states)).toMatchObject({
      label: 'Refresh',
      disabled: true,
      busy: false,
      status: 'Backing off until 14:32',
      tone: 'warning',
    });
    expect(button(states, until - 1).disabled).toBe(true);
    // Once the backoff has ended the button is back and the stale time is gone.
    expect(button(states, until)).toMatchObject({ disabled: false, status: null, tone: null });
  });

  it('words the host cap and a throttled outcome with their times', () => {
    const until = NOW + MINUTE; // 12:01 UTC
    const capped = refreshRefused({}, WORK_A, { reason: 'host_cap', until_ms: until }, NOW);
    expect(button(capped)).toMatchObject({
      disabled: true,
      status: 'This device made its calls to the provider this minute; try again at 12:01',
    });
    const throttled = applyRefreshFinished(
      {},
      finished({ outcome: 'throttled', windows: 0, until_ms: NOW + 5 * MINUTE }),
    );
    expect(button(throttled)).toMatchObject({
      disabled: true,
      status: 'The provider asked to wait until 12:05',
      tone: 'warning',
    });
    // A backoff the server gave no end for does not hold the button.
    const open = refreshRefused({}, WORK_A, { reason: 'backoff', until_ms: null }, NOW);
    expect(button(open)).toMatchObject({ disabled: false, status: 'Backing off' });
  });

  it('says "no refresh source" in plain words, naming a setup token', () => {
    const refused = refreshRefused({}, WORK_A, { reason: 'no_collector', until_ms: null }, NOW);
    expect(button(refused)).toMatchObject({
      disabled: false,
      status: 'No refresh source yet for this account',
      tone: 'info',
    });
    const setupToken = account(WORK_A, { credential_summary: summary() });
    expect(button(refused, NOW, setupToken).status).toBe(
      "No refresh source: a Claude setup token can't read the usage API, and this daemon " +
        "runs no setup-token probe. Its limits appear when the proxy carries the account's " +
        'traffic.',
    );
    // A usage endpoint's 403 ends as `unsupported`: no verdict on the credential.
    const noScope = applyRefreshFinished({}, finished({ outcome: 'unsupported', windows: 0 }));
    expect(button(noScope)).toMatchObject({
      status: "No refresh source yet: this credential can't read the provider's usage",
      tone: 'info',
      disabled: false,
    });
  });

  it.each([
    [
      'credential_unavailable',
      'credential_encrypted',
      "The stored credential is encrypted and the daemon can't open it",
    ],
    ['credential_unavailable', 'credential_missing', 'No credential is stored for this account'],
    [
      'credential_unavailable',
      'credential_unreadable',
      "The stored credential can't be used for a refresh",
    ],
    [
      'awaiting_agent_refresh',
      null,
      'The access token has expired; the agent renews it the next time it runs with this account',
    ],
    [
      'signed_out',
      null,
      'The provider says the account is signed out; refresh stops until its credential changes',
    ],
    ['invalid', null, 'The provider refused the credential; refresh stops until it changes'],
    ['drift', null, "The provider's answer changed shape; the collector needs an update"],
    ['error', null, 'The call failed; try again later'],
    ['settings_invalid', null, "The daemon's account limits configuration could not be read"],
    ['in_progress', null, 'A refresh of this account is already running'],
    ['teleported', null, 'Not refreshed (teleported)'],
  ])('words %s (%s) plainly', (reason, detail, text) => {
    const states = refreshRefused(
      {},
      WORK_A,
      { reason, until_ms: null, ...(detail === null ? {} : { detail }) },
      NOW,
    );
    expect(button(states).status).toBe(text);
    expect(button(states).disabled).toBe(false);
  });

  it('words a failed request by its status', () => {
    expect(refreshFailureMessage(404)).toBe('This account is no longer in the credential registry');
    expect(refreshFailureMessage(503)).toBe(
      'No refresh is possible here: refresh runs in the Agent Harbor daemon',
    );
    expect(refreshFailureMessage(401)).toContain('ah webui --open');
    expect(refreshFailureMessage(null)).toBe('Could not reach the daemon to refresh');
    expect(refreshFailureMessage(500)).toBe('The refresh request failed (HTTP 500)');
    const states = refreshFailed({}, WORK_A, refreshFailureMessage(404), NOW);
    expect(button(states)).toMatchObject({ disabled: false, tone: 'error' });
  });

  it('gives up waiting for a result after the timeout, so the button never stays disabled', () => {
    const states = refreshAccepted(
      refreshRequested({}, WORK_A, NOW),
      { refresh_id: 'r-1', accounts: [WORK_A] },
      NOW,
    );
    expect(button(states, NOW + REFRESH_RESULT_TIMEOUT_MS - 1).disabled).toBe(true);
    expect(button(states, NOW + REFRESH_RESULT_TIMEOUT_MS)).toMatchObject({
      disabled: false,
      busy: false,
      status: 'No result reached this page; the limits show what is stored',
    });
  });

  it('applies a refresh of all accounts: started, skipped with reasons, and already running', () => {
    let states = applyRefreshStarted(
      {},
      {
        refresh_id: 'other',
        account_id: 'claude:work-c',
        now_ms: NOW - SECOND,
      },
    );
    states = refreshAccepted(
      states,
      {
        refresh_id: 'all-1',
        accounts: [WORK_A],
        skipped: [
          { account_id: 'claude:work-b', reason: 'backoff', until_ms: NOW + HOUR },
          { account_id: 'codex:work-a', reason: 'no_collector' },
          { account_id: 'claude:work-c', reason: 'in_progress' },
          { account_id: 'claude:work-d', reason: 'in_progress' },
        ],
      },
      NOW,
    );
    expect(states[WORK_A]).toEqual({ phase: 'running', refreshId: 'all-1', sinceMs: NOW });
    expect(button(states, NOW, account('claude:work-b')).status).toBe('Backing off until 13:00');
    expect(button(states, NOW, account('codex:work-a')).status).toBe(
      'No refresh source yet for this account',
    );
    // The running refresh keeps its id and start; an unknown one runs from now.
    expect(states['claude:work-c']).toEqual({
      phase: 'running',
      refreshId: 'other',
      sinceMs: NOW - SECOND,
      started: true,
    });
    expect(states['claude:work-d']).toEqual({ phase: 'running', refreshId: null, sinceMs: NOW });
    // Its refresh_finished, under its own id, ends it.
    states = applyRefreshFinished(
      states,
      finished({ account_id: 'claude:work-d', refresh_id: 'elsewhere' }),
    );
    expect(states['claude:work-d']!.phase).toBe('finished');
  });

  it('summarizes Refresh all and holds it while any refresh runs', () => {
    expect(toRefreshAllModel({ phase: 'idle' }, {}, NOW)).toEqual({
      label: 'Refresh all',
      disabled: false,
      busy: false,
      status: null,
    });
    expect(toRefreshAllModel({ phase: 'requesting' }, {}, NOW)).toMatchObject({
      label: 'Refreshing…',
      disabled: true,
      status: 'Asking the daemon to refresh every account…',
    });
    const running = refreshAccepted({}, { refresh_id: 'a', accounts: [WORK_A] }, NOW);
    const accepted = { phase: 'accepted', started: 1, skipped: 2 } as const;
    expect(toRefreshAllModel(accepted, running, NOW)).toEqual({
      label: 'Refreshing…',
      disabled: true,
      busy: true,
      status: 'Refreshing 1 account; 2 accounts not refreshed (each row says why)',
    });
    const done = applyRefreshFinished(running, finished({ refresh_id: 'a' }));
    expect(toRefreshAllModel(accepted, done, NOW)).toMatchObject({
      disabled: false,
      status: 'Refreshed 1 account; 2 accounts not refreshed (each row says why)',
    });
    expect(toRefreshAllModel({ phase: 'accepted', started: 0, skipped: 1 }, {}, NOW).status).toBe(
      'No account could be refreshed now; 1 account not refreshed (each row says why)',
    );
    // A refresh that never reported back stops holding it.
    expect(toRefreshAllModel(accepted, running, NOW + REFRESH_RESULT_TIMEOUT_MS).disabled).toBe(
      false,
    );
  });

  it('puts the button on cards with a limit source only, through the dashboard model', () => {
    const states = refreshRefused({}, WORK_A, { reason: 'backoff', until_ms: NOW + HOUR }, NOW);
    const model = toDashboardModel(
      [account(WORK_A), account('opencode:work-a', { no_limit_source: true }, [])],
      'provider',
      DEFAULT_FILTERS,
      NOW,
      { ...UTC, refreshStates: states },
    );
    const cards = Object.fromEntries(
      model.groups.flatMap(group => group.cards).map(card => [card.accountId, card]),
    );
    expect(cards[WORK_A]!.refresh).toMatchObject({
      disabled: true,
      status: 'Backing off until 13:00',
    });
    expect(cards['opencode:work-a']!.refresh).toBeNull();
    // Without refresh states every card with a source is idle.
    expect(toAccountCardModel(account(WORK_A), NOW).refresh).toMatchObject({
      disabled: false,
      status: null,
    });
  });

  it('never renders a detail it does not know as text', () => {
    // `detail` is a fixed code from the server; an unknown one is not shown.
    const states = refreshRefused(
      {},
      WORK_A,
      { reason: 'credential_unavailable', until_ms: null, detail: 'sk-ant-oat01-NOTASECRET' },
      NOW,
    );
    expect(JSON.stringify(button(states))).not.toContain('sk-ant');
  });
});

describe('account-limits view model marks refreshes in flight and the setup-token probe (AL25)', () => {
  const WORK_A = 'claude:work-a';
  const setupToken = (overrides: Partial<AccountLimits> = {}) =>
    account(WORK_A, { credential_summary: summary(), ...overrides });
  const button = (states: RefreshStates, target = account(WORK_A), at = NOW) =>
    toRefreshButtonModel(target, states[target.account_id], at, UTC.clock);

  it('notes a refresh in flight with its age, and nothing without one', () => {
    const idle = toAccountCardModel(account(WORK_A), NOW, UTC);
    expect(idle.refreshing).toBeNull();
    const running = toAccountCardModel(
      account(WORK_A, {
        refreshing: {
          started_at_ms: NOW - 12 * SECOND,
          collector: 'anthropic.oauth_usage',
          trigger: 'stale',
        },
      }),
      NOW,
      UTC,
    );
    expect(running.refreshing).toBe('Refreshing… (started 12s ago)');
  });

  it('says a setup token is kept current by the bounded probe, and an OAuth login for free', () => {
    expect(toAccountCardModel(setupToken(), NOW, UTC).refreshNote).toBe(
      'Kept current by a bounded one-token probe; a Claude Code /login (OAuth) credential is ' +
        'refreshed for free',
    );
    expect(toAccountCardModel(account(WORK_A), NOW, UTC).refreshNote).toBeNull();
  });

  it('names a probe refresh and its refusals as the CLI does', () => {
    const ok = applyRefreshFinished(
      {},
      { refresh_id: 'r-1', account_id: WORK_A, outcome: 'ok', windows: 2, now_ms: NOW },
    );
    expect(button(ok, setupToken()).status).toBe(
      'Refreshed by a one-token probe of the Messages API (2 windows)',
    );
    const excluded = refreshRefused(
      {},
      WORK_A,
      { reason: 'no_collector', until_ms: null, detail: 'probe_excluded' },
      NOW,
    );
    expect(button(excluded, setupToken()).status).toBe(
      'Not refreshed: probes are turned off for this account ' +
        '(credentials.account-limits.probe.exclude-accounts)',
    );
    const throttled = refreshRefused(
      {},
      WORK_A,
      { reason: 'backoff', until_ms: NOW + 30 * MINUTE, detail: 'probe_min_interval' },
      NOW,
    );
    expect(button(throttled, setupToken())).toMatchObject({
      disabled: true,
      status: 'Probed recently; next probe allowed at 12:30',
    });
    const unhealthy = refreshRefused(
      {},
      WORK_A,
      { reason: 'credential_unavailable', until_ms: null, detail: 'credential_unhealthy' },
      NOW,
    );
    expect(button(unhealthy, setupToken()).status).toContain('ah credentials verify');
  });

  it('shows an unattended refresh as running and leaves no outcome behind it', () => {
    let states = applyRefreshStarted(
      {},
      { refresh_id: 'unattended-7', account_id: WORK_A, now_ms: NOW, trigger: 'stale' },
    );
    expect(button(states)).toMatchObject({ busy: true, label: 'Refreshing…' });
    states = applyRefreshFinished(states, {
      refresh_id: 'unattended-7',
      account_id: WORK_A,
      outcome: 'error',
      windows: 0,
      now_ms: NOW + SECOND,
      trigger: 'stale',
    });
    expect(states[WORK_A]).toBeUndefined();
    expect(button(states)).toMatchObject({ busy: false, status: null });
    // It never takes over the operator's own refresh.
    const requested = refreshRequested({}, WORK_A, NOW);
    expect(
      applyRefreshStarted(requested, {
        refresh_id: 'unattended-8',
        account_id: WORK_A,
        now_ms: NOW,
        trigger: 'stale',
      }),
    ).toBe(requested);
  });
});

describe('account-limits view model says where the merged state comes from (AL16)', () => {
  const list = (sync_status?: AccountLimitsList['sync_status']): AccountLimitsList => ({
    now_ms: NOW,
    accounts: [],
    ...(sync_status ? { sync_status } : {}),
  });

  it('reads the sync status of the list and keeps it across window updates', () => {
    const state = stateFromList(
      list({ state: 'connected', server: 'hub', last_sync_at_ms: NOW - 12 * SECOND }),
      NOW,
    );
    expect(state.syncStatus?.state).toBe('connected');
    const down = applySyncStatus(state, {
      state: 'unreachable',
      server: 'hub',
      unreachable_since_ms: NOW - 5 * MINUTE,
      reason: 'unreachable',
    });
    expect(down.syncStatus?.state).toBe('unreachable');
    expect(state.syncStatus?.state).toBe('connected');
    expect(stateFromList(list(), NOW).syncStatus).toBeUndefined();
  });

  it('words every state as the CLI does', () => {
    expect(
      toSyncLine({ state: 'connected', server: 'hub', last_sync_at_ms: NOW - 12 * SECOND }, NOW),
    ).toEqual({ tone: 'ok', text: 'Merged from server hub, last sync 12s ago' });
    expect(
      toSyncLine(
        { state: 'unreachable', server: 'hub', unreachable_since_ms: NOW - HOUR },
        NOW,
        UTC.clock,
      ),
    ).toEqual({
      tone: 'warning',
      text: "Server hub unreachable since 11:00 — showing this device's data",
    });
    expect(
      toSyncLine(
        {
          state: 'unreachable',
          server: 'hub',
          unreachable_since_ms: NOW - HOUR,
          reason: 'device_identity_required',
        },
        NOW,
        UTC.clock,
      )?.text,
    ).toContain("it refused this device's credential");
    expect(toSyncLine({ state: 'local' }, NOW)).toEqual({
      tone: 'muted',
      text: "This device's data only (no sync server)",
    });
    expect(toSyncLine({ state: 'connecting', server: 'hub' }, NOW)?.tone).toBe('muted');
    expect(toSyncLine(undefined, NOW)).toBeNull();
  });

  it('puts the line on the dashboard model', () => {
    const model = toDashboardModel([], 'provider', DEFAULT_FILTERS, NOW, {
      ...UTC,
      syncStatus: { state: 'local' },
    });
    expect(model.syncLine?.text).toBe("This device's data only (no sync server)");
    expect(toDashboardModel([], 'provider', DEFAULT_FILTERS, NOW, UTC).syncLine).toBeNull();
  });
});

describe('account-limits view model follows refreshes live and shows the last refresh and fallback (AL26)', () => {
  const WORK_A = 'claude:work-a';
  const fellBack: AccountLastRefresh = {
    finished_at_ms: NOW - 2 * MINUTE,
    trigger: 'stale',
    served_by: 'browser_page',
    source: 'browser_page',
    outcome: 'ok',
    windows: 2,
    fell_back: true,
    attempts: [
      {
        collector: 'anthropic.oauth_usage',
        source: 'provider_api',
        outcome: 'error',
        error_code: 'status_5xx',
        called: true,
      },
      { collector: 'browser_page', source: 'browser_page', outcome: 'ok', called: true },
    ],
  };
  const direct: AccountLastRefresh = {
    finished_at_ms: NOW - 10 * SECOND,
    trigger: 'manual',
    served_by: 'anthropic.oauth_usage',
    source: 'provider_api',
    outcome: 'ok',
    windows: 3,
    fell_back: false,
    attempts: [
      { collector: 'anthropic.oauth_usage', source: 'provider_api', outcome: 'ok', called: true },
    ],
  };
  const state = () => stateFromList({ now_ms: NOW, accounts: [account(WORK_A)] }, NOW);

  it("marks the card refreshing on the daemon's own refresh_started and clears it on refresh_finished", () => {
    const started = applyRefreshActivityStarted(state(), {
      refresh_id: 'unattended-3',
      account_id: WORK_A,
      now_ms: NOW,
      trigger: 'stale',
      collector: 'browser_page',
    });
    expect(started.applied).toBe(true);
    const marked = started.state.accounts[0]!;
    expect(marked.refreshing).toEqual({
      started_at_ms: NOW,
      collector: 'browser_page',
      trigger: 'stale',
    });
    expect(toAccountCardModel(marked, NOW + 4 * SECOND, UTC).refreshing).toBe(
      'Refreshing… (started just now)',
    );
    const finished = applyRefreshActivityFinished(started.state, {
      refresh_id: 'unattended-3',
      account_id: WORK_A,
      outcome: 'ok',
      collector: 'browser_page',
      windows: 2,
      now_ms: NOW + 5 * SECOND,
      trigger: 'stale',
    });
    expect(finished.state.accounts[0]!.refreshing).toBeUndefined();
    expect(toAccountCardModel(finished.state.accounts[0]!, NOW, UTC).refreshing).toBeNull();
    // An operator's refresh (no trigger) is marked as manual.
    const manual = applyRefreshActivityStarted(state(), {
      refresh_id: 'r-1',
      account_id: WORK_A,
      now_ms: NOW,
    });
    expect(manual.state.accounts[0]!.refreshing?.trigger).toBe('manual');
    // An account the list does not hold is not applied (the page re-reads).
    expect(
      applyRefreshActivityStarted(state(), {
        refresh_id: 'r-2',
        account_id: 'claude:unknown',
        now_ms: NOW,
      }).applied,
    ).toBe(false);
  });

  it('keeps the mark until the last of two overlapping refreshes of the account finishes', () => {
    // An operator's refresh (r-1) and the daemon's stale turn (unattended-7)
    // of the same account overlap; the stale turn ends first.
    const manual = applyRefreshActivityStarted(state(), {
      refresh_id: 'r-1',
      account_id: WORK_A,
      now_ms: NOW,
    }).state;
    const both = applyRefreshActivityStarted(manual, {
      refresh_id: 'unattended-7',
      account_id: WORK_A,
      now_ms: NOW + 2 * SECOND,
      trigger: 'stale',
      collector: 'anthropic.oauth_usage',
    }).state;
    const staleDone = applyRefreshActivityFinished(both, {
      refresh_id: 'unattended-7',
      account_id: WORK_A,
      outcome: 'error',
      collector: 'anthropic.oauth_usage',
      windows: 0,
      now_ms: NOW + 3 * SECOND,
      trigger: 'stale',
    });
    expect(staleDone.applied).toBe(true);
    expect(staleDone.state.accounts[0]!.refreshing?.started_at_ms).toBe(NOW);
    expect(toAccountCardModel(staleDone.state.accounts[0]!, NOW + 4 * SECOND, UTC).refreshing).toBe(
      'Refreshing… (started just now)',
    );
    // The operator's refresh ends: the mark goes, and nothing stays open.
    const allDone = applyRefreshActivityFinished(staleDone.state, {
      refresh_id: 'r-1',
      account_id: WORK_A,
      outcome: 'ok',
      collector: 'browser_page',
      windows: 2,
      now_ms: NOW + 9 * SECOND,
    }).state;
    expect(allDone.accounts[0]!.refreshing).toBeUndefined();
    expect(allDone.refreshRuns?.[WORK_A]).toBeUndefined();
    // Finishing the earlier run first moves the mark to the later run's start.
    const earlyDone = applyRefreshActivityFinished(both, {
      refresh_id: 'r-1',
      account_id: WORK_A,
      outcome: 'ok',
      windows: 2,
      now_ms: NOW + 3 * SECOND,
    }).state;
    expect(earlyDone.accounts[0]!.refreshing?.started_at_ms).toBe(NOW + 2 * SECOND);
    // A finish this page never saw start (the list's mark, from before the
    // page opened) still clears it when no other run is open.
    const listed = stateFromList(
      {
        now_ms: NOW,
        accounts: [
          account(WORK_A, {
            refreshing: { started_at_ms: NOW - SECOND, trigger: 'stale' },
          }),
        ],
      },
      NOW,
    );
    expect(
      applyRefreshActivityFinished(listed, {
        refresh_id: 'unattended-1',
        account_id: WORK_A,
        outcome: 'ok',
        windows: 1,
        now_ms: NOW,
        trigger: 'stale',
      }).state.accounts[0]!.refreshing,
    ).toBeUndefined();
  });

  it('applies refresh_recorded and shows which path served and why it fell back', () => {
    const recorded = applyRefreshRecorded(
      state(),
      { account_id: WORK_A, last_refresh: fellBack, last_fallback: fellBack, now_ms: NOW },
      NOW,
    );
    expect(recorded.applied).toBe(true);
    const card = toAccountCardModel(recorded.state.accounts[0]!, NOW, UTC);
    expect(card.lastRefresh).toMatchObject({
      text: 'Last refresh 2m ago via browser, after provider API: error (status_5xx)',
      tone: 'ok',
      source: 'browser',
      servedBy: 'browser_page',
      fellBack: true,
      trigger: 'stale',
    });
    expect(card.lastRefresh?.attempts).toEqual([
      {
        collector: 'anthropic.oauth_usage',
        sourceLabel: 'provider API',
        outcomeLabel: 'error',
        errorCode: 'status_5xx',
        called: true,
      },
      {
        collector: 'browser_page',
        sourceLabel: 'browser',
        outcomeLabel: 'ok',
        errorCode: null,
        called: true,
      },
    ]);
    // The last refresh is the fallback itself: not repeated.
    expect(card.lastFallback).toBeNull();

    // A later refresh that did not fall back: the earlier fallback stays.
    const later = applyRefreshRecorded(
      recorded.state,
      { account_id: WORK_A, last_refresh: direct, last_fallback: fellBack, now_ms: NOW },
      NOW,
    );
    const card2 = toAccountCardModel(later.state.accounts[0]!, NOW, UTC);
    expect(card2.lastRefresh?.text).toBe('Last refresh 10s ago via provider API');
    expect(card2.lastRefresh?.fellBack).toBe(false);
    expect(card2.lastFallback?.text).toBe(
      'Last fallback 2m ago via browser, after provider API: error (status_5xx)',
    );
  });

  it('says when no path served, and names a path passed over', () => {
    const none: AccountLastRefresh = {
      finished_at_ms: NOW - HOUR,
      trigger: 'stale',
      outcome: 'drift',
      windows: 0,
      fell_back: true,
      attempts: [
        {
          collector: 'anthropic.oauth_usage',
          source: 'provider_api',
          outcome: 'throttled',
          called: false,
        },
        { collector: 'browser_page', source: 'browser_page', outcome: 'drift', called: true },
      ],
    };
    const card = toAccountCardModel(account(WORK_A, { last_refresh: none }), NOW, UTC);
    expect(card.lastRefresh).toMatchObject({
      text:
        'Last refresh 1h ago: no path served (provider API: provider throttled, passed over; ' +
        'browser: drift)',
      tone: 'warning',
      source: null,
      servedBy: null,
    });
  });

  it('copies only whitelisted fields of a record', () => {
    const leaky = {
      ...fellBack,
      token: 'sk-ant-oat01-LEAK',
      attempts: [{ ...fellBack.attempts[0]!, message: 'Bearer sk-ant-oat01-LEAK' }],
    } as unknown as AccountLastRefresh;
    const card = toAccountCardModel(account(WORK_A, { last_refresh: leaky }), NOW, UTC);
    expect(JSON.stringify(card)).not.toContain('LEAK');
  });

  it('shows no record without one (a server, or before any refresh)', () => {
    const card = toAccountCardModel(account(WORK_A), NOW, UTC);
    expect(card.lastRefresh).toBeNull();
    expect(card.lastFallback).toBeNull();
  });
});

// =============================================================================
// AL27: bankable resets
// =============================================================================

describe('account-limits view model shows bankable resets apart from the meters (AL27)', () => {
  /** An account's banked-reset row (invented values). */
  function bankedRow(
    count: number,
    overrides: Partial<AccountLimitWindow> = {},
  ): AccountLimitWindow {
    return window({
      window_kind: 'credits',
      scope: RESET_CREDITS_SCOPE,
      used_percent: null,
      limit_value: count,
      unit: 'resets',
      reset_at_ms: null,
      window_seconds: null,
      source: 'proxy_body',
      source_detail: '/backend-api/wham/usage',
      observed_at_ms: NOW - 20 * MINUTE,
      ...overrides,
    });
  }

  it('gives a Codex card its banked count as one field, never a meter', () => {
    const card = toAccountCardModel(
      account('codex:work-b', {}, [
        window(),
        window({ window_kind: 'credits', limit_value: 12.5, unit: 'credits', reset_at_ms: null }),
        bankedRow(3),
      ]),
      NOW,
      UTC,
    );
    expect(card.bankableResets).toEqual({
      count: 3,
      nextAvailableAtMs: null,
      window: null,
      label: '3 banked',
      bankedCount: null,
      expiresAtMs: null,
      confirmed: true,
      stale: false,
      age: '20m ago',
      source: 'proxy',
    });
    expect(card.meters.map(meter => meter.key)).toEqual(['rolling_5h:', 'credits:']);
    expect(
      toAccountCardModel(account('codex:work-b', {}, [bankedRow(0)]), NOW).bankableResets?.label,
    ).toBe('0 banked');
  });

  it('gives a Claude card "1 available" or "next: <time>", unconfirmed (U)', () => {
    const usable = toAccountCardModel(
      account('claude:work-a', {}, [window(), bankedRow(1, { label: 'five_hour' })]),
      NOW,
      UTC,
    ).bankableResets;
    expect(usable?.label).toBe('1 available');
    expect(usable?.window).toBe('five_hour');
    expect(usable?.confirmed).toBe(false);
    const later = toAccountCardModel(
      account('claude:work-a', {}, [bankedRow(0, { reset_at_ms: NOW + 3 * HOUR })]),
      NOW,
      UTC,
    ).bankableResets;
    expect(later?.count).toBe(0);
    expect(later?.nextAvailableAtMs).toBe(NOW + 3 * HOUR);
    expect(later?.label).toBe('next: 15:00');
    const passed = toAccountCardModel(
      account('claude:work-a', {}, [
        bankedRow(0, { reset_at_ms: NOW - MINUTE, freshness: 'rolled_over' }),
      ]),
      NOW,
      UTC,
    ).bankableResets;
    expect(passed?.label).toBe('next: 11:59 (passed; not observed since)');
  });

  // AL-AREQ17 (CLD-M10): Claude's grants show every banked reset and the
  // soonest expiry; an expiry row of an older body is not paired.
  it('gives a Claude card with grants "<n> banked · expires <time>"', () => {
    const expiry = (count: number, overrides: Partial<AccountLimitWindow> = {}) =>
      bankedRow(count, {
        scope: RESET_CREDITS_EXPIRY_SCOPE,
        reset_at_ms: NOW + 3 * HOUR,
        ...overrides,
      });
    const card = toAccountCardModel(
      account('claude:work-a', {}, [window(), bankedRow(1), expiry(3)]),
      NOW,
      UTC,
    );
    expect(card.bankableResets?.label).toBe('3 banked · expires 15:00 · 1 usable');
    expect(card.bankableResets?.bankedCount).toBe(3);
    expect(card.bankableResets?.expiresAtMs).toBe(NOW + 3 * HOUR);
    expect(card.meters.map(meter => meter.key)).toEqual(['rolling_5h:']);
    const older = toAccountCardModel(
      account('claude:work-a', {}, [
        bankedRow(1),
        expiry(3, { observed_at_ms: NOW - 30 * MINUTE }),
      ]),
      NOW,
      UTC,
    ).bankableResets;
    expect(older?.label).toBe('1 available');
    expect(older?.bankedCount).toBeNull();
  });

  it('marks a stale reading and falls back to the served field', () => {
    const stale = toAccountCardModel(
      account('codex:work-b', {}, [bankedRow(2, { freshness: 'stale' })]),
      NOW,
    );
    expect(stale.bankableResets?.stale).toBe(true);
    const served = toAccountCardModel(
      account('codex:work-b', {
        reset_credits: {
          available_count: 4,
          observed_at_ms: NOW - HOUR,
          freshness: 'fresh',
          source: 'provider_api',
          device_id: 'device-a',
          confirmed: true,
        },
      }),
      NOW,
    );
    expect(served.bankableResets?.count).toBe(4);
    expect(served.bankableResets?.source).toBe('provider API');
  });

  it('is null for an account with no such feature (negative control)', () => {
    expect(toAccountCardModel(account('claude:work-a'), NOW).bankableResets).toBeNull();
    // A credits balance of another scope is no banked count, nor is a fraction.
    const codex = toAccountCardModel(
      account('codex:work-b', {}, [
        window({ window_kind: 'credits', limit_value: 3, unit: 'credits' }),
        bankedRow(2.5),
      ]),
      NOW,
    );
    expect(codex.bankableResets).toBeNull();
  });

  it('tells "not observed yet" from "no such feature" (R13)', () => {
    // Claude and Codex have the feature: no reading yet is "not observed".
    const claude = toAccountCardModel(account('claude:work-a'), NOW);
    expect(claude.bankableResets).toBeNull();
    expect(claude.bankableSupported).toBe(true);
    const codex = toAccountCardModel(account('codex:work-b'), NOW);
    expect(codex.bankableResets).toBeNull();
    expect(codex.bankableSupported).toBe(true);
    expect(providerHasBankableResets('anthropic')).toBe(true);
    expect(providerHasBankableResets('openai-chatgpt')).toBe(true);
    // A provider without the feature (negative control).
    const copilot = toAccountCardModel(
      account('copilot:work-a', { limit_provider: 'github-copilot' }),
      NOW,
    );
    expect(copilot.bankableResets).toBeNull();
    expect(copilot.bankableSupported).toBe(false);
    expect(providerHasBankableResets('github-copilot')).toBe(false);
    expect(providerHasBankableResets('anthropic-api')).toBe(false);
    // A reading decides over the provider list.
    const reported = toAccountCardModel(
      account('copilot:work-b', { limit_provider: 'github-copilot' }, [bankedRow(1)]),
      NOW,
    );
    expect(reported.bankableResets?.count).toBe(1);
    expect(reported.bankableSupported).toBe(true);
  });

  it('follows a window_updated event of the row', () => {
    const list: AccountLimitsList = {
      now_ms: NOW,
      accounts: [account('codex:work-b', {}, [window(), bankedRow(3)])],
    };
    const result = applyWindowUpdated(
      stateFromList(list, NOW),
      {
        account_id: 'codex:work-b',
        availability: list.accounts[0]!.availability,
        window: bankedRow(2, { observed_at_ms: NOW }),
        now_ms: NOW,
      },
      NOW,
    );
    expect(toAccountCardModel(result.state.accounts[0]!, NOW).bankableResets?.count).toBe(2);
  });
});

// =============================================================================
// AL28 (AL-WEBUI-SORT, AL-WEBUI-DENSE): pacing, the sort keys and the dense row
// =============================================================================

describe('account-limits view model sorts by 5h underutilization and draws the ideal burn (AL28)', () => {
  /**
   * The vectors `ah_account_limits::pacing` is tested against too
   * (`crates/ah-account-limits/src/pacing.rs`): the view model's fallback for
   * a server without `pacing`, and its live evaluation, must agree with them.
   */
  interface SharedVector {
    name: string;
    windows: Array<Partial<AccountLimitWindow>>;
    expected: {
      state: string;
      score: number | null;
      used_fraction: number | null;
      expected_fraction: number | null;
      depleted_window: string | null;
      nearest_reset_at_ms: number | null;
    };
  }
  const vectorsFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/pacing/vectors.json',
  );
  const shared = JSON.parse(readFileSync(vectorsFile, 'utf8')) as {
    now_ms: number;
    vectors: SharedVector[];
  };

  const near = (actual: number | null, expected: number | null, label: string) => {
    if (expected === null) {
      expect(actual, label).toBeNull();
    } else {
      expect(actual, label).not.toBeNull();
      expect(Math.abs((actual ?? NaN) - expected), label).toBeLessThan(1e-9);
    }
  };

  /** A 5-hour window `elapsed` into its 5 hours at NOW, `used` % used. */
  const fiveHour = (used: number | null, elapsedMs: number, overrides = {}) =>
    window({
      used_percent: used,
      reset_at_ms: NOW + 5 * HOUR - elapsedMs,
      window_seconds: 18_000,
      ...overrides,
    });
  const weekly = (used: number, overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      window_kind: 'weekly',
      used_percent: used,
      reset_at_ms: NOW + 3 * DAY,
      window_seconds: 604_800,
      ...overrides,
    });

  it('agrees with the server rule on every shared vector', () => {
    expect(shared.vectors.length).toBeGreaterThanOrEqual(10);
    for (const vector of shared.vectors) {
      const windows = vector.windows.map(fields => window({ label: null, ...fields }));
      const read = pacingOf(windows, shared.now_ms);
      expect(read.state, vector.name).toBe(vector.expected.state);
      near(read.score, vector.expected.score, `${vector.name}: score`);
      near(read.usedFraction, vector.expected.used_fraction, `${vector.name}: used`);
      near(read.expectedFraction, vector.expected.expected_fraction, `${vector.name}: expected`);
      expect(read.depletedWindow, vector.name).toBe(vector.expected.depleted_window);
      expect(read.nearestResetAtMs, vector.name).toBe(vector.expected.nearest_reset_at_ms);
    }
  });

  it('scores the midpoint, nothing used, a just-started window and a passed reset', () => {
    expect(pacingOf([fiveHour(50, 150 * MINUTE)], NOW).score).toBeCloseTo(1, 12);
    expect(pacingOf([fiveHour(20, 150 * MINUTE)], NOW).score).toBeCloseTo(0.4, 12);
    expect(pacingOf([fiveHour(0, 0)], NOW)).toMatchObject({ state: 'paced', score: 0 });
    expect(pacingOf([fiveHour(0, 0, { reset_at_ms: null })], NOW).score).toBe(0);
    // One percent in the first second is floored at one minute: 3, not +infinity.
    expect(pacingOf([fiveHour(1, SECOND)], NOW).score).toBeCloseTo(3, 9);
    // A reset observed as passed (no rollover presumed) counts the whole window.
    const passed = fiveHour(70, 5 * HOUR + 30 * MINUTE, { observed_at_ms: NOW - 10 * MINUTE });
    expect(pacingOf([passed], NOW).score).toBeCloseTo(0.7, 12);
  });

  it('orders finite scores, then unknown, then depleted (weekly first, AL45), ties by account id', () => {
    const accounts = [
      account('claude:depleted-5h', {}, [fiveHour(100, HOUR, { status: 'limited' })]),
      account('claude:no-data', {}, []),
      account('codex:fast', {}, [fiveHour(90, HOUR)]),
      account('claude:weekly-out', {}, [fiveHour(5, HOUR), weekly(100, { status: 'limited' })]),
      account('codex:idle', {}, [fiveHour(0, HOUR)]),
      account('claude:slow-b', {}, [fiveHour(10, 150 * MINUTE)]),
      account('claude:slow-a', {}, [fiveHour(10, 150 * MINUTE)]),
      account('codex:no-reset', {}, [fiveHour(30, 0, { reset_at_ms: null })]),
    ];
    const order = sortAccounts(accounts, 'underutilization', NOW).map(a => a.account_id);
    expect(order).toEqual([
      'codex:idle',
      'claude:slow-a',
      'claude:slow-b',
      'codex:fast',
      'claude:no-data',
      'codex:no-reset',
      // AL45: the weekly-depleted account before the 5-hour-depleted one.
      'claude:weekly-out',
      'claude:depleted-5h',
    ]);
    // The default, and the dashboard's single group in that order.
    expect(DEFAULT_SORT).toBe('underutilization');
    const model = toDashboardModel(accounts, DEFAULT_SORT, DEFAULT_FILTERS, NOW, UTC);
    expect(model.groups).toHaveLength(1);
    expect(model.groups[0]!.cards.map(card => card.accountId)).toEqual(order);
    expect(model.groups[0]!.cards[0]!.pacing.state).toBe('paced');
    expect(model.groups[0]!.cards[6]!.pacingLabel).toBe('depleted (weekly)');
  });

  /**
   * The order vectors `ah_account_limits_hub::dense::sort_accounts` is tested
   * against too (AL45, operator request 2026-11-02): the depleted groups by
   * their reset and the by-provider order, so the page and the terminal
   * surfaces cannot drift apart.
   */
  interface OrderVector {
    name: string;
    accounts: Array<{
      account_id: string;
      limit_provider: string;
      windows: Array<Partial<AccountLimitWindow>>;
    }>;
    expected: {
      underutilization: string[];
      provider: Array<{ provider: string; accounts: string[] }>;
    };
  }
  const orderFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/pacing/order_vectors.json',
  );
  const orderVectors = JSON.parse(readFileSync(orderFile, 'utf8')) as {
    now_ms: number;
    vectors: OrderVector[];
  };

  it('agrees with the terminal surfaces on every shared order vector (AL45)', () => {
    expect(orderVectors.now_ms).toBe(NOW);
    expect(orderVectors.vectors.length).toBeGreaterThanOrEqual(3);
    for (const vector of orderVectors.vectors) {
      const accounts = vector.accounts.map(row =>
        account(
          row.account_id,
          { limit_provider: row.limit_provider },
          row.windows.map(fields => window({ label: null, ...fields })),
        ),
      );
      expect(
        sortAccounts(accounts, 'underutilization', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.underutilization);
      // The flat `provider` order is the terminal surfaces' (provider id).
      expect(
        sortAccounts(accounts, 'provider', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.provider.flatMap(group => group.accounts));
      // The page's groups (laid out by label) hold the same members in order.
      const model = toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC);
      const groups = new Map(
        model.groups.map(group => [group.provider, group.cards.map(card => card.accountId)]),
      );
      for (const group of vector.expected.provider) {
        expect(groups.get(group.provider), `${vector.name}: ${group.provider}`).toEqual(
          group.accounts,
        );
      }
      expect(groups.size, vector.name).toBe(vector.expected.provider.length);
    }
  });

  it('puts weekly-depleted accounts first by weekly reset, whatever the 5-hour window reads (AL45)', () => {
    const weeklyOut = (resetAt: number | null) =>
      weekly(100, { status: 'limited', reset_at_ms: resetAt });
    const keys = {
      // A depleted 5-hour window does not make a weekly-depleted account 5h.
      both: depletionKeyOf([fiveHour(100, HOUR, { status: 'limited' }), weeklyOut(NOW + DAY)], NOW),
      fiveOnly: depletionKeyOf([fiveHour(100, HOUR, { status: 'limited' }), weekly(40)], NOW),
      none: depletionKeyOf([fiveHour(10, HOUR), weekly(40)], NOW),
    };
    expect(keys.both).toEqual({ group: 'weekly', resetAtMs: NOW + DAY, weeklyRemainingPercent: 0 });
    expect(keys.fiveOnly).toEqual({
      group: 'rolling_5h',
      resetAtMs: NOW + 4 * HOUR,
      weeklyRemainingPercent: 60,
    });
    expect(keys.none.group).toBeNull();
    expect(compareDepleted(keys.both, keys.fiveOnly)).toBeLessThan(0);
    expect(compareDepleted(keys.fiveOnly, keys.none)).toBeLessThan(0);
    expect(compareDepleted(keys.none, depletionKeyOf([], NOW))).toBe(0);
    // A weekly window that rolls over while the page is open leaves the
    // group: the order follows the clock, not only the list.
    const rolling = account('claude:rolling', {}, [weeklyOut(NOW + MINUTE)]);
    const later = account('claude:later', {}, [weeklyOut(NOW + 2 * HOUR)]);
    const ids = (at: number) =>
      sortAccounts([later, rolling], 'provider', at).map(a => a.account_id);
    expect(ids(NOW)).toEqual(['claude:rolling', 'claude:later']);
    expect(ids(NOW + 2 * MINUTE)).toEqual(['claude:later', 'claude:rolling']);
  });

  it('re-sorts as time passes and as a window_updated arrives, from windows alone', () => {
    // Equal use, different window starts: the older window is further along,
    // so the same 30 % is the slower pace there.
    const early = account('claude:early', {}, [fiveHour(30, HOUR)]);
    const late = account('claude:late', {}, [fiveHour(30, 4 * HOUR)]);
    const ids = (accounts: AccountLimits[], at: number) =>
      sortAccounts(accounts, 'underutilization', at).map(a => a.account_id);
    expect(ids([early, late], NOW)).toEqual(['claude:late', 'claude:early']);
    // A served `pacing` from the list does not freeze the order: an update of
    // claude:late's window (it hit its limit) moves it last.
    const served = {
      ...late,
      pacing: {
        state: 'paced',
        score: 0.375,
        used_fraction: 0.3,
        expected_fraction: 0.8,
        depleted_window: null,
        nearest_reset_at_ms: NOW + HOUR,
      },
    };
    const state = stateFromList({ now_ms: NOW, accounts: [early, served] }, NOW);
    const updated = applyWindowUpdated(
      state,
      {
        account_id: 'claude:late',
        window: fiveHour(100, 4 * HOUR, { status: 'limited', observed_at_ms: NOW }),
        availability: { state: 'at', available_at_ms: NOW + HOUR, reason: null, stale: false },
        now_ms: NOW + SECOND,
      },
      NOW,
    );
    expect(updated.applied).toBe(true);
    expect(ids(updated.state.accounts, NOW + SECOND)).toEqual(['claude:early', 'claude:late']);
  });

  it('sorts by nearest reset, alphabetically and by account age, unknowns last', () => {
    const accounts = [
      account('codex:b', { created_at_ms: NOW - 10 * DAY }, [fiveHour(10, 4 * HOUR)]),
      account('claude:z', { created_at_ms: NOW - 40 * DAY }, [fiveHour(10, HOUR)]),
      account('claude:a', {}, []),
      // The banked-reset row's time is no limit reset.
      account('codex:a', { created_at_ms: NOW - 40 * DAY }, [
        weekly(20),
        window({
          window_kind: 'credits',
          scope: RESET_CREDITS_SCOPE,
          limit_value: 1,
          reset_at_ms: NOW + MINUTE,
          used_percent: null,
        }),
      ]),
    ];
    const ids = (sort: Parameters<typeof sortAccounts>[1]) =>
      sortAccounts(accounts, sort, NOW).map(a => a.account_id);
    expect(ids('nearest_reset')).toEqual(['codex:b', 'claude:z', 'codex:a', 'claude:a']);
    expect(ids('alphabetical')).toEqual(['claude:a', 'claude:z', 'codex:a', 'codex:b']);
    expect(ids('account_age')).toEqual(['claude:z', 'codex:a', 'codex:b', 'claude:a']);
    expect(nearestResetAtMs(accounts[3]!.windows, NOW)).toBe(NOW + 3 * DAY);
    // Every key is offered, the default first.
    expect(SORT_OPTIONS.map(option => option.value)).toEqual([
      'underutilization',
      'nearest_reset',
      'alphabetical',
      'account_age',
      'availability',
      'provider',
    ]);
  });

  it('reads a saved sort back, and falls back to the default for anything else', () => {
    expect(SORT_STORAGE_KEY).toBe('agent-harbor.account-limits.sort');
    for (const option of SORT_OPTIONS) {
      expect(parseSortPreference(option.value)).toBe(option.value);
    }
    for (const stored of [null, undefined, '', 'by-color', 'UNDERUTILIZATION']) {
      expect(parseSortPreference(stored)).toBe('underutilization');
    }
  });

  it('puts the ideal-burn marker at the elapsed share and colors under, over and depleted', () => {
    const card = (windows: AccountLimitWindow[]) =>
      toAccountCardModel(account('claude:work-a', {}, windows), NOW, UTC);
    // Midpoint of the 5-hour window, two days into the weekly one.
    const under = card([fiveHour(20, 150 * MINUTE), weekly(40, { reset_at_ms: NOW + 5 * DAY })]);
    expect(under.fiveHour).toMatchObject({
      key: 'rolling_5h',
      percent: 20,
      percentLabel: '20%',
      expectedPercent: 50,
      pace: 'under',
      resetIn: '2h30m',
      resetAt: '14:30',
    });
    expect(under.weekly!.expectedPercent).toBeCloseTo((2 / 7) * 100, 9);
    expect(under.weekly!.pace).toBe('over');
    expect(under.weekly!.resetIn).toBe('5d0h');
    expect(under.fiveHour!.description).toBe(
      '5h limit 20% used, ideal burn 50% by now (under ideal burn)',
    );
    // At the marker is not over it.
    expect(card([fiveHour(50, 150 * MINUTE)]).fiveHour!.pace).toBe('under');
    expect(card([fiveHour(51, 150 * MINUTE)]).fiveHour!.pace).toBe('over');
    // Depleted: a full bar, whatever the share says.
    const depleted = card([fiveHour(97, HOUR, { status: 'limited', freshness: 'held' })]);
    expect(depleted.fiveHour).toMatchObject({ percent: 100, pace: 'depleted' });
    // No reset time: no marker, pace unknown; no window: no bar.
    const noReset = card([fiveHour(30, 0, { reset_at_ms: null })]);
    expect(noReset.fiveHour).toMatchObject({
      expectedPercent: null,
      pace: 'unknown',
      resetIn: null,
    });
    expect(noReset.weekly).toBeNull();
    // A rolled-over window: its reset time only (AL51), and no marker.
    const rolled = card([fiveHour(80, 5 * HOUR + MINUTE, { observed_at_ms: NOW - HOUR })]);
    expect(rolled.fiveHour).toMatchObject({
      kind: 'reset',
      percent: null,
      percentLabel: null,
      resetLabel: 'reset at 11:59',
      expectedPercent: null,
      eta: null,
    });
    // A scoped window is the detail's, not the row's.
    expect(card([fiveHour(10, HOUR, { scope: 'opus' })]).fiveHour).toBeNull();
  });

  it('formats the compact reset times', () => {
    expect(formatCompactDuration(45 * SECOND)).toBe('45s');
    expect(formatCompactDuration(12 * MINUTE + 5 * SECOND)).toBe('12m');
    expect(formatCompactDuration(2 * HOUR + 14 * MINUTE)).toBe('2h14m');
    expect(formatCompactDuration(2 * HOUR + 5 * MINUTE)).toBe('2h05m');
    expect(formatCompactDuration(3 * DAY + 6 * HOUR + 59 * MINUTE)).toBe('3d6h');
    expect(formatCompactDuration(-5)).toBe('0s');
  });
});

// =============================================================================
// G3: user-facing guidance (re-authenticate, update, no limit source)
// =============================================================================

describe('account-limits view model tells the user what to do about an account (G3)', () => {
  const collector = (last_outcome: string | null) => ({
    collector: 'minimax.remains',
    last_outcome,
    last_success_at_ms: NOW - HOUR,
    next_due_at_ms: NOW + HOUR,
    backoff_until_ms: null,
  });

  it('shows nothing for a known-good account', () => {
    expect(accountGuidance(account('claude:work'))).toBeNull();
    expect(toAccountCardModel(account('claude:work'), NOW).guidance).toBeNull();
    expect(accountGuidance(account('opencode:mm', { collectors: [collector('ok')] }))).toBeNull();
  });

  it('asks to re-authenticate an account whose credential the provider refused', () => {
    for (const overrides of [
      { signed_in: 'invalid' },
      { signed_in: 'signed_out' },
      { collectors: [collector('invalid')] },
    ] as Partial<AccountLimits>[]) {
      const guidance = accountGuidance(account('claude:work', overrides));
      expect(guidance?.kind).toBe('reauth');
      expect(guidance?.tone).toBe('error');
      expect(guidance?.title).toBe('Re-authenticate work');
      expect(guidance?.command).toBe('ah credentials reauth work');
      expect(guidance?.href).toBeNull();
    }
    // A coding-plan key is re-minted on its dashboard and added again.
    const minimax = accountGuidance(
      account('opencode:mm', { limit_provider: 'minimax', collectors: [collector('invalid')] }),
    );
    expect(minimax?.command).toBe('ah accounts add minimax --label mm --replace');
    expect(minimax?.href).toBe('https://platform.minimax.io');
  });

  it('asks to update Agent Harbor after drift, without hiding the readings', () => {
    const drifted = account('opencode:mm', {
      limit_provider: 'minimax',
      collectors: [collector('drift')],
    });
    const card = toAccountCardModel(drifted, NOW);
    expect(card.guidance?.kind).toBe('update');
    expect(card.guidance?.tone).toBe('warning');
    expect(card.guidance?.text).toContain('MiniMax changed how it reports usage');
    expect(card.meters.length).toBe(1);
  });

  it('puts re-authentication before an update', () => {
    const both = account('opencode:mm', {
      signed_in: 'invalid',
      collectors: [collector('drift')],
    });
    expect(accountGuidance(both)?.kind).toBe('reauth');
  });

  /**
   * OB7: each coding-plan provider has a label and a canonical mapping back
   * to the `ah accounts add <provider>` key that re-mints its key. Moonshot's
   * two products are two limit providers and two keys: `moonshot` is the
   * pay-as-you-go Kimi API Platform, re-minted with `kimi-platform`, and
   * `kimi-code` is the membership, re-minted with `kimi` at its own console.
   * Crossing the two would send the operator to mint the wrong key.
   */
  it('maps every coding-plan provider to its label and its re-mint command (OB7)', () => {
    const expected = [
      ['zai', 'Z.ai', 'ah accounts add zai --label a --replace', 'https://z.ai'],
      [
        'minimax',
        'MiniMax',
        'ah accounts add minimax --label a --replace',
        'https://platform.minimax.io',
      ],
      [
        'moonshot',
        'Kimi API Platform',
        'ah accounts add kimi-platform --label a --replace',
        'https://platform.moonshot.ai',
      ],
      [
        'kimi-code',
        'Kimi Code',
        'ah accounts add kimi --label a --replace',
        'https://www.kimi.com/code/console',
      ],
    ] as const;
    for (const [provider, label, command, href] of expected) {
      const sealed = account('opencode:a', { limit_provider: provider });
      expect(providerLabel(provider)).toBe(label);
      expect(toAccountCardModel(sealed, NOW).providerLabel).toBe(label);
      const refused = account('opencode:a', {
        limit_provider: provider,
        collectors: [collector('invalid')],
      });
      expect(accountGuidance(refused)?.command).toBe(command);
      expect(accountGuidance(refused)?.href).toBe(href);
    }
  });

  it('explains an account of an unknown provider instead of a bare id', () => {
    const amp = account('amp:me', { limit_provider: 'unknown', no_limit_source: true }, []);
    const guidance = accountGuidance(amp);
    expect(guidance?.kind).toBe('no_source');
    expect(guidance?.tone).toBe('info');
    // A known provider with no limit source (a Gemini API key) is not "unknown".
    expect(
      accountGuidance(account('gemini:k', { limit_provider: 'google-api', no_limit_source: true })),
    ).toBeNull();
  });
});

// =============================================================================
// AL31: plans read by the subscription model
// =============================================================================

describe('account-limits view model shows the plan as the subscription model reads it (AL31)', () => {
  it('names a known tier, keeps an unknown one verbatim and marked, and drops nothing', () => {
    expect(
      toSubscriptionModel({ family: 'grok', tier: 'x.premium_plus', raw_tier: 'X Premium+' }),
    ).toMatchObject({ label: 'Grok · X Premium+', tierUnknown: false });
    expect(toSubscriptionModel({ family: 'minimax', raw_tier: 'Plus' })).toMatchObject({
      label: 'MiniMax · Plus (unrecognized)',
      tierLabel: 'Plus',
      tierUnknown: true,
    });
    expect(toSubscriptionModel({ family: 'cursor' })).toMatchObject({
      label: 'Cursor',
      tierLabel: null,
      tierUnknown: false,
    });
    expect(toSubscriptionModel(undefined)).toBeNull();
    // A family a newer server names is shown as sent.
    expect(toSubscriptionModel({ family: 'newco', raw_tier: 'gold' })?.label).toBe(
      'newco · gold (unrecognized)',
    );
    expect(
      toSubscriptionModel({ family: 'x', tier: 'x.premium_plus', surfaces: ['grok', 'cursor'] })
        ?.surfaceLabels,
    ).toEqual(['Grok', 'Cursor']);
  });

  it('carries the view on the card and replaces it from a credentials update', () => {
    const grok = account('grok:gmail', {
      limit_provider: 'xai',
      plan_tier: 'SuperGrok Heavy',
      subscription: { family: 'grok', tier: 'SuperGrok Heavy', raw_tier: 'SuperGrok Heavy' },
    });
    expect(toAccountCardModel(grok, NOW).subscription?.label).toBe('Grok · SuperGrok Heavy');
    expect(toAccountCardModel(account('claude:work'), NOW).subscription).toBeNull();

    const state = stateFromList({ accounts: [grok], now_ms: NOW } as AccountLimitsList, NOW);
    const { state: updated } = applyCredentialsUpdated(
      state,
      {
        account_id: 'grok:gmail',
        signed_in: 'signed_in',
        plan_tier: 'X Premium+',
        subscription: { family: 'grok', tier: 'x.premium_plus', raw_tier: 'X Premium+' },
        availability: grok.availability,
        credentials: [],
        now_ms: NOW,
      },
      NOW,
    );
    expect(updated.accounts[0]?.subscription?.tier).toBe('x.premium_plus');
    // An update from a server that predates AL31 drops the stale view.
    const { state: older } = applyCredentialsUpdated(
      updated,
      {
        account_id: 'grok:gmail',
        signed_in: 'signed_in',
        plan_tier: 'X Premium+',
        availability: grok.availability,
        credentials: [],
        now_ms: NOW,
      },
      NOW,
    );
    expect(older.accounts[0]?.subscription).toBeUndefined();
  });
});

// =============================================================================
// The AL44 polish: the ETA to a limit, provider marks, friendly times, and
// "Refresh all" per row
// =============================================================================

describe('account-limits view model polishes the dense table (AL44)', () => {
  /**
   * The vectors `ah_account_limits::limit_eta` is tested against too
   * (`crates/ah-account-limits/src/pacing.rs`), so the live evaluation here
   * cannot drift from the served `limit_eta`.
   */
  interface EtaVector {
    name: string;
    window: Partial<AccountLimitWindow>;
    expected: { state: string; at_ms: number | null };
  }
  const etaFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/pacing/eta_vectors.json',
  );
  const etaVectors = JSON.parse(readFileSync(etaFile, 'utf8')) as {
    now_ms: number;
    vectors: EtaVector[];
  };

  it('agrees with the server rule on every shared ETA vector', () => {
    expect(etaVectors.now_ms).toBe(NOW);
    expect(etaVectors.vectors.length).toBeGreaterThanOrEqual(12);
    for (const vector of etaVectors.vectors) {
      // As served at now_ms: observed now, so no client-side rollover applies.
      const served = window({ ...vector.window, observed_at_ms: NOW });
      const eta = limitEtaOf(served, NOW);
      expect(eta.state, vector.name).toBe(vector.expected.state);
      expect(eta.atMs, vector.name).toBe(vector.expected.at_ms);
    }
  });

  it('projects the ETA live: edge cases and a window that rolls over while open', () => {
    // One hour into a 5-hour window at 50 %: the limit in an hour.
    const over = window({ used_percent: 50, reset_at_ms: NOW + 4 * HOUR });
    expect(limitEtaOf(over, NOW)).toEqual({ state: 'exhausts_at', atMs: NOW + HOUR });
    // Half an hour later the same reading projects further out (the burn is
    // averaged over a longer elapsed time).
    expect(limitEtaOf(over, NOW + 30 * MINUTE).atMs).toBe(NOW + 2 * HOUR);
    // u = 0, u >= 1 and a limited status.
    expect(limitEtaOf(window({ used_percent: 0 }), NOW).state).toBe('idle');
    expect(limitEtaOf(window({ used_percent: 100 }), NOW)).toEqual({
      state: 'limited',
      atMs: NOW + 2 * HOUR,
    });
    expect(limitEtaOf(window({ used_percent: 30, status: 'limited' }), NOW).state).toBe('limited');
    // The elapsed floor: 1 % one second into a window projects 100 minutes.
    const opened = window({ used_percent: 1, reset_at_ms: NOW + 5 * HOUR - SECOND });
    expect(limitEtaOf(opened, NOW).atMs).toBe(NOW - SECOND + 100 * MINUTE);
    // A window that rolls over while the page is open reads idle (presumed 0).
    const rolling = window({ used_percent: 80, reset_at_ms: NOW + MINUTE });
    expect(limitEtaOf(rolling, NOW).state).toBe('not_before_reset');
    expect(limitEtaOf(rolling, NOW + 2 * MINUTE).state).toBe('idle');
    // Unknown data.
    expect(limitEtaOf(window({ used_percent: null }), NOW).state).toBe('unknown');
    expect(limitEtaOf(window({ reset_at_ms: null }), NOW).state).toBe('unknown');
  });

  it('labels the ETA compactly, with the friendly time on hover', () => {
    const over = window({ used_percent: 50, reset_at_ms: NOW + 4 * HOUR });
    expect(toLimitEtaModel(over, '5h', NOW, UTC.clock)).toEqual({
      state: 'exhausts_at',
      label: 'limit in ~1h00m',
      title: 'At this rate the 5h limit is reached at 13:00, before it resets at 16:00',
    });
    expect(
      toLimitEtaModel(
        window({ used_percent: 20, reset_at_ms: NOW + 150 * MINUTE }),
        '5h',
        NOW,
        UTC.clock,
      ),
    ).toMatchObject({ state: 'not_before_reset', label: 'ok until reset' });
    expect(
      toLimitEtaModel(
        window({ window_kind: 'weekly', used_percent: 100, reset_at_ms: NOW + 2 * DAY }),
        'weekly',
        NOW,
        UTC.clock,
      ),
    ).toEqual({
      state: 'limited',
      label: 'limited',
      title: 'The weekly limit is reached until Fri 12:00',
    });
    expect(toLimitEtaModel(window({ used_percent: 0 }), '5h', NOW, UTC.clock).label).toBe('idle');
    expect(toLimitEtaModel(window({ used_percent: null }), '5h', NOW, UTC.clock)).toEqual({
      state: 'unknown',
      label: null,
      title: null,
    });
    // The bar carries it, and keeps the share for assistive technology only.
    const bar = toLimitBarModel([over], 'rolling_5h', NOW, UTC)!;
    expect(bar.eta?.label).toBe('limit in ~1h00m');
    expect(bar.percent).toBe(50);
    expect(bar.description).toContain('50% used');
  });

  it('names each provider with a neutral monogram and falls back for an unknown one', () => {
    expect(providerMark('anthropic')).toEqual({
      monogram: 'Cl',
      hue: 22,
      label: 'Claude subscription',
    });
    expect(providerMark('openai-chatgpt')).toMatchObject({
      monogram: 'CG',
      label: 'ChatGPT / Codex',
    });
    expect(providerMark('zai')).toMatchObject({ monogram: 'Z', label: 'Z.ai' });
    // Every labelled provider has a mark of its own.
    for (const provider of ['anthropic-api', 'google-code-assist', 'github-copilot', 'kimi-code']) {
      expect(providerMark(provider).hue, provider).not.toBeNull();
      expect(providerMark(provider).label, provider).toBe(providerLabel(provider));
    }
    // A provider a later server adds: neutral, its first letters, its id as the name.
    expect(providerMark('acme-cloud')).toEqual({ monogram: 'Ac', hue: null, label: 'acme-cloud' });
    expect(providerMark('---')).toEqual({ monogram: '?', hue: null, label: '---' });
    expect(providerMark('unknown')).toEqual({ monogram: '?', hue: null, label: 'Other providers' });
    const card = toAccountCardModel(account('codex:work-b'), NOW, UTC);
    expect(card.providerMark.label).toBe('ChatGPT / Codex');
  });

  it('formats times relative and friendly in the given zone, never as raw ISO', () => {
    const tokyo = { timeZone: 'Asia/Tokyo', locale: 'en-US' };
    // 12:00 UTC is 21:00 in Tokyo: the same local day, then the next one.
    expect(formatClockTime(NOW + HOUR, NOW, tokyo)).toBe('22:00');
    expect(formatClockTime(NOW + 4 * HOUR, NOW, tokyo)).toBe('Thu 01:00');
    expect(formatClockTime(NOW - 2 * DAY, NOW, tokyo)).toBe('Mon 21:00');
    expect(formatClockTime(NOW + 10 * DAY, NOW, tokyo)).toBe('Oct 31, 21:00');
    expect(formatClockTime(NOW - 400 * DAY, NOW, tokyo)).toBe('Sep 16, 2025, 21:00');
    expect(formatFriendlyDate(NOW - DAY, NOW, tokyo)).toBe('Oct 20');
    expect(formatFriendlyDate(NOW + 400 * DAY, NOW, tokyo)).toBe('Nov 25, 2027');
    // A whole card renders no ISO timestamp anywhere.
    const card = toAccountCardModel(
      account('claude:work-a', {
        credentials: [
          facts({
            access_expires_at_ms: NOW + 3 * DAY,
            factors: [{ kind: 'totp', label: 'authenticator', enrolled_at: NOW - 30 * DAY }],
          }),
        ],
      }),
      NOW,
      { clock: tokyo },
    );
    expect(JSON.stringify(card)).not.toMatch(/\d{4}-\d{2}-\d{2}/);
    expect(card.credential!.expiries[0]!.at).toBe('Sat 21:00');
    expect(card.credential!.factors[0]!.enrolledLabel).toBe('Sep 21');
    expect(card.provenance!.observedAt).toBe('20:57');
  });

  describe('Refresh all, per row', () => {
    const WORK_A = 'claude:work-a';
    const note = (states: RefreshStates, at = NOW, target = account(WORK_A), newest = NOW - HOUR) =>
      toRowRefreshNote(target, states[target.account_id], newest, at, UTC.clock);

    it('says per row why an account was not refreshed, and nothing once it was', () => {
      const states = refreshAccepted(
        {},
        {
          refresh_id: 'all-1',
          accounts: [WORK_A],
          skipped: [
            { account_id: 'claude:work-b', reason: 'no_collector' },
            { account_id: 'claude:work-c', reason: 'backoff', until_ms: NOW + HOUR },
            {
              account_id: 'claude:work-d',
              reason: 'credential_unavailable',
              detail: 'credential_encrypted',
            },
          ],
        },
        NOW,
      );
      expect(note(states, NOW, account('claude:work-b'))).toEqual({
        text: 'no refresh path',
        tone: 'info',
        title: 'Not refreshed: No refresh source yet for this account',
      });
      expect(note(states, NOW, account('claude:work-c'))).toMatchObject({
        text: 'backing off until 13:00',
        tone: 'warning',
      });
      expect(note(states, NOW, account('claude:work-d'))?.text).toBe('credential unavailable');
      // The backoff is over: nothing to say.
      expect(note(states, NOW + HOUR, account('claude:work-c'))).toBeNull();
      // A reading newer than the outcome speaks for itself.
      expect(note(states, NOW, account('claude:work-b'), NOW + SECOND)).toBeNull();

      // The accepted account: queued until its own turn, then nothing while
      // it runs ("Refreshing…" shows), and nothing once it read the account.
      expect(note(states)).toMatchObject({ text: 'queued', tone: 'progress' });
      let next = applyRefreshStarted(states, {
        refresh_id: 'all-1',
        account_id: WORK_A,
        now_ms: NOW + SECOND,
      });
      expect(note(next)).toBeNull();
      next = applyRefreshFinished(next, {
        refresh_id: 'all-1',
        account_id: WORK_A,
        outcome: 'ok',
        windows: 2,
        now_ms: NOW + 2 * SECOND,
      });
      expect(note(next, NOW + 3 * SECOND)).toBeNull();
      // A refresh that ran and failed says so in the row.
      const failed = applyRefreshFinished(states, {
        refresh_id: 'all-1',
        account_id: WORK_A,
        outcome: 'host_cap',
        windows: 0,
        until_ms: NOW + MINUTE,
        now_ms: NOW + 2 * SECOND,
      });
      expect(note(failed, NOW + 3 * SECOND)).toMatchObject({ text: 'rate-capped until 12:01' });
      // A POST that failed outright.
      expect(note(refreshFailed({}, WORK_A, 'Could not reach the daemon to refresh', NOW))).toEqual(
        {
          text: 'refresh failed',
          tone: 'error',
          title: 'Not refreshed: Could not reach the daemon to refresh',
        },
      );
    });

    it("measures a queued account's timeout from its refresh's last progress", () => {
      let states = refreshAccepted(
        {},
        { refresh_id: 'all-1', accounts: [WORK_A, 'claude:work-b', 'claude:work-c'] },
        NOW,
      );
      // Two minutes pass while the first two accounts run.
      states = applyRefreshStarted(states, {
        refresh_id: 'all-1',
        account_id: WORK_A,
        now_ms: NOW + 50 * SECOND,
      });
      states = applyRefreshFinished(states, {
        refresh_id: 'all-1',
        account_id: WORK_A,
        outcome: 'ok',
        windows: 1,
        now_ms: NOW + 70 * SECOND,
      });
      states = applyRefreshStarted(states, {
        refresh_id: 'all-1',
        account_id: 'claude:work-b',
        now_ms: NOW + 110 * SECOND,
      });
      const at = NOW + REFRESH_RESULT_TIMEOUT_MS + 10 * SECOND;
      // The last account is still queued, not given up on: its timer
      // restarted at the refresh's latest progress.
      expect(states['claude:work-c']).toMatchObject({
        phase: 'running',
        sinceMs: NOW + 110 * SECOND,
      });
      expect(note(states, at, account('claude:work-c'))?.text).toBe('queued');
      expect(
        toRefreshButtonModel(account('claude:work-c'), states['claude:work-c'], at, UTC.clock).busy,
      ).toBe(true);
      // Without any progress for the whole timeout it is released.
      const silent = NOW + 110 * SECOND + REFRESH_RESULT_TIMEOUT_MS;
      expect(note(states, silent, account('claude:work-c'))).toBeNull();
      expect(
        toRefreshButtonModel(account('claude:work-c'), states['claude:work-c'], silent, UTC.clock)
          .status,
      ).toBe('No result reached this page; the limits show what is stored');
    });

    it('puts the note on the card through the dashboard model', () => {
      const states = refreshRefused({}, WORK_A, { reason: 'no_collector', until_ms: null }, NOW);
      const model = toDashboardModel([account(WORK_A)], 'alphabetical', DEFAULT_FILTERS, NOW, {
        ...UTC,
        refreshStates: states,
      });
      expect(model.groups[0]!.cards[0]!.rowRefreshNote?.text).toBe('no refresh path');
      // An account with no limit source has none (no refresh can read it).
      const none = toAccountCardModel(account(WORK_A, { no_limit_source: true }, []), NOW, {
        ...UTC,
        refreshStates: states,
      });
      expect(none.rowRefreshNote).toBeNull();
    });
  });
});

// =============================================================================
// AL41: the hub's view, its local fallback, and other devices' refreshes
// =============================================================================

describe('account-limits view model words every view origin (AL41)', () => {
  /** 11:00 UTC: when the outage began. */
  const SINCE = NOW - HOUR;
  /** 10:00 UTC: the local copy's last merge with the hub. */
  const AS_OF = NOW - 2 * HOUR;
  const fallback = (overrides: Partial<AccountLimitsView> = {}): AccountLimitsView => ({
    origin: 'local_fallback',
    hub: 'hub-a',
    as_of_ms: AS_OF,
    hub_unreachable_since_ms: SINCE,
    reason: 'unreachable',
    scope: 'fleet',
    ...overrides,
  });
  /** `view` without the optional members `keys` (an older or unnamed hub). */
  const omit = (view: AccountLimitsView, ...keys: Array<keyof AccountLimitsView>) =>
    Object.fromEntries(
      Object.entries(view).filter(([key]) => !keys.includes(key as keyof AccountLimitsView)),
    ) as unknown as AccountLimitsView;
  const line = (view: AccountLimitsView | undefined, live?: 'connecting' | 'live' | 'polling') =>
    toViewLine(view, NOW, { ...UTC, ...(live ? { live } : {}) });

  it("words the hub's view as a quiet line, with how the page is updated", () => {
    const hub: AccountLimitsView = { origin: 'hub', hub: 'hub-a', as_of_ms: NOW };
    expect(line(hub, 'live')).toEqual({
      origin: 'hub',
      tone: 'info',
      banner: false,
      text: 'Fleet view from hub hub-a · live',
    });
    expect(line(hub, 'polling').text).toBe('Fleet view from hub hub-a · updating every 60 s');
    expect(line(hub).text).toBe('Fleet view from hub hub-a');
    // A WebUI the hub serves itself: its answers name no catalog entry.
    expect(line({ origin: 'hub', as_of_ms: NOW }, 'live').text).toBe(
      'Fleet view from this hub · live',
    );
  });

  it('words a device without a hub as a quiet line', () => {
    expect(line({ origin: 'local_only', as_of_ms: null, reason: 'not_configured' })).toEqual({
      origin: 'local_only',
      tone: 'info',
      banner: false,
      text: "This device's data only (no hub configured)",
    });
  });

  it("words the fleet fallback as a banner naming the hub, what failed and the copy's time", () => {
    const cases: Array<[string, string]> = [
      [
        'unreachable',
        "Hub hub-a unreachable since 11:00; showing this device's local copy as of 10:00",
      ],
      [
        'timeout',
        "Hub hub-a not answering since 11:00; showing this device's local copy as of 10:00",
      ],
      [
        'refused',
        "Hub hub-a refused this device's credential since 11:00; showing this device's local " +
          'copy as of 10:00. Check its [servers.hub-a] entry, or run ah login --server hub-a',
      ],
      [
        'unavailable',
        "Hub hub-a unavailable (server error) since 11:00; showing this device's local copy as of 10:00",
      ],
      [
        'unsupported',
        "Hub hub-a does not serve account limits since 11:00; showing this device's local copy " +
          'as of 10:00',
      ],
      // AL49: a hub named by several addresses.
      [
        'all_addresses_unreachable',
        "Hub hub-a unreachable at every address since 11:00; showing this device's local copy " +
          'as of 10:00',
      ],
      [
        'all_addresses_timeout',
        "Hub hub-a not answering at any address since 11:00; showing this device's local copy " +
          'as of 10:00',
      ],
      // A reason a later daemon may add is never guessed at.
      [
        'some_new_reason',
        "Hub hub-a could not be read since 11:00; showing this device's local copy as of 10:00",
      ],
    ];
    for (const [reason, text] of cases) {
      expect(line(fallback({ reason }), 'live'), reason).toEqual({
        origin: 'local_fallback',
        tone: 'warning',
        banner: true,
        text,
      });
    }
    // The copy's time is a friendly local time: the weekday beyond today.
    expect(line(fallback({ as_of_ms: NOW - 2 * DAY + HOUR })).text).toBe(
      "Hub hub-a unreachable since 11:00; showing this device's local copy as of Mon 13:00",
    );
    // Without a catalog name or an outage start, it still says what it is.
    expect(line(omit(fallback(), 'hub', 'hub_unreachable_since_ms')).text).toBe(
      "The hub unreachable; showing this device's local copy as of 10:00",
    );
  });

  it("words the own-device fallback: this device's readings only, and why", () => {
    expect(line(fallback({ scope: 'own_device', as_of_ms: NOW - 2 * DAY }))).toEqual({
      origin: 'local_fallback',
      tone: 'warning',
      banner: true,
      text:
        "Hub hub-a unreachable since 11:00; showing this device's own readings only (the fleet " +
        'copy, as of Mon 12:00, is too old to show)',
    });
    expect(line(fallback({ scope: 'own_device', as_of_ms: null })).text).toBe(
      "Hub hub-a unreachable since 11:00; showing this device's own readings only (this device " +
        'has no fleet copy)',
    );
  });

  it('words a local copy asked for as a banner that is not the hub view', () => {
    expect(
      line({
        origin: 'local',
        hub: 'hub-a',
        as_of_ms: AS_OF,
        reason: 'forced_local',
        scope: 'fleet',
      }),
    ).toEqual({
      origin: 'local',
      tone: 'warning',
      banner: true,
      text: "Showing this device's local copy as of 10:00, as asked; not hub hub-a's fleet view",
    });
  });

  it('reads a list without a view (a daemon older than AL40) as local', () => {
    const list: AccountLimitsList = { now_ms: NOW, accounts: [account('claude:work-a')] };
    const state = stateFromList(list, NOW);
    expect(state.view).toBeUndefined();
    const model = toDashboardModel(state.accounts, DEFAULT_SORT, DEFAULT_FILTERS, NOW, UTC);
    expect(model.viewLine).toEqual({
      origin: 'local',
      tone: 'warning',
      banner: true,
      text: "Showing this device's local copy; this daemon does not report a hub view",
    });
  });

  it('no wording of a fallback or a local copy reads like the hub view', () => {
    const views: Array<AccountLimitsView | undefined> = [
      undefined,
      { origin: 'local', as_of_ms: null, reason: 'forced_local', scope: 'fleet' },
      { origin: 'local', hub: 'hub-a', as_of_ms: AS_OF, reason: 'forced_local', scope: 'fleet' },
      { origin: 'some_new_origin', hub: 'hub-a', as_of_ms: NOW },
    ];
    for (const reason of ['unreachable', 'timeout', 'refused', 'unavailable', 'unsupported', 'x']) {
      for (const scope of ['fleet', 'own_device']) {
        for (const as_of_ms of [AS_OF, null]) {
          views.push(fallback({ reason, scope, as_of_ms }));
          views.push(omit(fallback({ reason, scope, as_of_ms }), 'hub'));
        }
      }
    }
    for (const view of views) {
      for (const live of ['live', 'polling', 'connecting'] as const) {
        const model = line(view, live);
        const what = JSON.stringify(view);
        expect(model.tone, what).toBe('warning');
        expect(model.banner, what).toBe(true);
        expect(model.text, what).not.toMatch(/fleet view from/i);
        expect(model.text, what).not.toContain('· live');
      }
    }
    // The positive control: only the hub's own view reads so.
    expect(line({ origin: 'hub', hub: 'hub-a', as_of_ms: NOW }, 'live').text).toMatch(
      /^Fleet view from hub hub-a/,
    );
  });

  it('keeps the view of the list and the snapshot, and follows a view event', () => {
    const hub: AccountLimitsView = { origin: 'hub', hub: 'hub-a', as_of_ms: NOW };
    const state = stateFromList({ now_ms: NOW, accounts: [], view: hub }, NOW);
    expect(state.view).toEqual(hub);
    const down = applyView(state, fallback());
    expect(down.view?.origin).toBe('local_fallback');
    expect(state.view).toEqual(hub);
    const model = toDashboardModel(down.accounts, DEFAULT_SORT, DEFAULT_FILTERS, NOW, {
      ...UTC,
      ...(down.view ? { view: down.view } : {}),
      live: 'live',
    });
    expect(model.viewLine.banner).toBe(true);
    expect(model.viewLine.text).toContain('Hub hub-a unreachable since 11:00');
  });

  it("keeps the AL16 line under a view only while this device's readings do not reach the hub", () => {
    const hub: AccountLimitsView = { origin: 'hub', hub: 'hub-a', as_of_ms: NOW };
    const model = (syncStatus: AccountLimitsList['sync_status']) =>
      toDashboardModel([], DEFAULT_SORT, DEFAULT_FILTERS, NOW, {
        ...UTC,
        view: hub,
        ...(syncStatus ? { syncStatus } : {}),
      }).syncLine;
    expect(
      model({ state: 'connected', server: 'hub-a', last_sync_at_ms: NOW - SECOND }),
    ).toBeNull();
    expect(model({ state: 'connecting', server: 'hub-a' })).toBeNull();
    expect(model(undefined)).toBeNull();
    expect(
      model({
        state: 'unreachable',
        server: 'hub-a',
        unreachable_since_ms: SINCE,
        reason: 'unreachable',
      }),
    ).toEqual({
      tone: 'warning',
      text: "This device's readings have not reached hub hub-a since 11:00",
    });
    expect(
      toPushLine(
        { state: 'unreachable', server: 'hub-a', reason: 'device_identity_required' },
        NOW,
        UTC.clock,
      )?.text,
    ).toBe(
      "This device's readings have not reached hub hub-a (it refused this device's credential)",
    );
    expect(model({ state: 'connected', server: 'hub-a', reason: 'hub_partial' })).toEqual({
      tone: 'warning',
      text: 'Hub hub-a does not store credential expiry or refresh state; update it',
    });
  });
});

describe('account-limits view model follows other devices and the hub acknowledgement (AL41)', () => {
  const WORK_A = 'claude:work-a';
  const WORK_B = 'claude:work-b';
  const viaApi: AccountLastRefresh = {
    finished_at_ms: NOW - 2 * MINUTE,
    trigger: 'scheduled',
    served_by: 'anthropic.oauth_usage',
    source: 'provider_api',
    outcome: 'ok',
    windows: 2,
    fell_back: false,
    attempts: [
      { collector: 'anthropic.oauth_usage', source: 'provider_api', outcome: 'ok', called: true },
    ],
    device_id: 'device-b',
  };

  it("applies another device's refresh mark and record from the re-read accounts", () => {
    const state = stateFromList({ now_ms: NOW, accounts: [account(WORK_A), account(WORK_B)] }, NOW);
    const reread = account(WORK_A, {
      // The windows of a re-read are not applied: their own events do.
      windows: [window({ used_percent: 99 })],
      refreshing: { started_at_ms: NOW - 12 * SECOND, trigger: 'stale', device_id: 'device-b' },
      last_refresh: viaApi,
      collectors: [
        {
          collector: 'anthropic.oauth_usage',
          last_outcome: 'ok',
          last_success_at_ms: NOW - 2 * MINUTE,
          next_due_at_ms: null,
          backoff_until_ms: null,
        },
      ],
    });
    const result = applyDeviceStatus(
      state,
      { device_id: 'device-b', accounts: [WORK_A], now_ms: NOW + 5 * SECOND },
      [reread],
      NOW,
    );
    expect(result.applied).toBe(true);
    const card = toAccountCardModel(result.state.accounts[0]!, NOW, UTC);
    expect(card.refreshing).toBe('Refreshing… on device-b (started 12s ago)');
    expect(card.lastRefresh?.text).toBe('Last refresh 2m ago on device-b via provider API');
    expect(card.lastRefresh?.deviceId).toBe('device-b');
    expect(result.state.accounts[0]!.collectors).toHaveLength(1);
    expect(result.state.accounts[0]!.windows[0]!.used_percent).toBe(40);
    // The other account and the input are untouched; the clock is re-based.
    expect(result.state.accounts[1]).toBe(state.accounts[1]);
    expect(state.accounts[0]!.refreshing).toBeUndefined();
    expect(result.state.clockOffsetMs).toBe(5 * SECOND);

    // The device's refresh ended: the re-read has no mark, and the card none.
    const ended = applyDeviceStatus(
      result.state,
      { device_id: 'device-b', accounts: [WORK_A], now_ms: NOW + 9 * SECOND },
      [account(WORK_A, { last_refresh: viaApi })],
      NOW,
    );
    expect(toAccountCardModel(ended.state.accounts[0]!, NOW, UTC).refreshing).toBeNull();
  });

  it("keeps this daemon's open refresh, and re-reads the list for an account it does not hold", () => {
    let state = stateFromList({ now_ms: NOW, accounts: [account(WORK_A)] }, NOW);
    state = applyRefreshActivityStarted(state, {
      refresh_id: 'r-own',
      account_id: WORK_A,
      now_ms: NOW - 3 * SECOND,
    }).state;
    const kept = applyDeviceStatus(
      state,
      { device_id: 'device-b', accounts: [WORK_A], now_ms: NOW },
      [account(WORK_A)],
      NOW,
    );
    expect(kept.state.accounts[0]!.refreshing?.started_at_ms).toBe(NOW - 3 * SECOND);
    // A new account, or one the re-read did not return: the caller re-reads the list.
    const unknown = applyDeviceStatus(
      state,
      { device_id: 'device-b', accounts: ['claude:work-new'], now_ms: NOW },
      [account('claude:work-new')],
      NOW,
    );
    expect(unknown).toEqual({ state, applied: false });
    expect(
      applyDeviceStatus(state, { device_id: 'device-b', accounts: [WORK_A], now_ms: NOW }, [], NOW)
        .applied,
    ).toBe(false);
  });

  it('names no device for a record or mark that carries none (an older server)', () => {
    const { device_id: _device, ...record } = viaApi;
    const card = toAccountCardModel(
      account(WORK_A, {
        last_refresh: record,
        refreshing: { started_at_ms: NOW - 12 * SECOND, trigger: 'manual' },
      }),
      NOW,
      UTC,
    );
    expect(card.lastRefresh?.text).toBe('Last refresh 2m ago via provider API');
    expect(card.lastRefresh?.deviceId).toBeNull();
    expect(card.refreshing).toBe('Refreshing… (started 12s ago)');
  });

  it("says the reading is in only after refresh_pushed while the page shows the hub's view", () => {
    const finished: AccountLimitsRefreshFinished = {
      refresh_id: 'r-1',
      account_id: WORK_A,
      outcome: 'ok',
      windows: 2,
      now_ms: NOW,
    };
    const button = (states: RefreshStates, at = NOW + SECOND) =>
      toRefreshButtonModel(account(WORK_A), states[WORK_A], at, UTC.clock);
    const running = refreshAccepted({}, { refresh_id: 'r-1', accounts: [WORK_A] }, NOW - SECOND);
    const waiting = applyRefreshFinished(running, finished, { awaitPush: true });
    expect(button(waiting)).toMatchObject({
      disabled: false,
      status: 'Refreshed from the provider API (2 windows) on this device; sending it to the hub…',
      tone: 'progress',
    });
    // Another refresh's acknowledgement changes nothing.
    expect(
      applyRefreshPushed(waiting, {
        refresh_id: 'r-other',
        account_id: WORK_A,
        acked: true,
        now_ms: NOW,
      }),
    ).toBe(waiting);
    const acked = applyRefreshPushed(waiting, {
      refresh_id: 'r-1',
      account_id: WORK_A,
      acked: true,
      now_ms: NOW + SECOND,
    });
    expect(button(acked)).toMatchObject({
      status: 'Refreshed from the provider API (2 windows); the hub has it',
      tone: 'ok',
    });
    const failed = applyRefreshPushed(waiting, {
      refresh_id: 'r-1',
      account_id: WORK_A,
      acked: false,
      now_ms: NOW + SECOND,
    });
    expect(button(failed)).toMatchObject({
      status:
        'Refreshed from the provider API (2 windows) on this device; the hub has not ' +
        'acknowledged it yet',
      tone: 'warning',
    });
    // A push that never reports back is given up on, as a refresh is.
    expect(button(waiting, NOW + REFRESH_RESULT_TIMEOUT_MS)).toMatchObject({
      status:
        'Refreshed from the provider API (2 windows) on this device; the hub has not confirmed ' +
        'it yet',
      tone: 'warning',
    });
    // A local copy: the reading is in once the refresh ends, and a late
    // refresh_pushed changes nothing.
    const local = applyRefreshFinished(running, finished);
    expect(button(local).status).toBe('Refreshed from the provider API (2 windows)');
    expect(
      applyRefreshPushed(local, {
        refresh_id: 'r-1',
        account_id: WORK_A,
        acked: true,
        now_ms: NOW,
      }),
    ).toBe(local);
    // A refresh that read nothing waits for no push.
    const nothing = applyRefreshFinished(
      running,
      { ...finished, outcome: 'no_collector', windows: 0 },
      { awaitPush: true },
    );
    expect(button(nothing).status).toBe('No refresh source yet for this account');
  });
});

// One adaptive layout (AL44 addendum, 2026-11-02; spec § WebUI dashboard,
// "One adaptive layout"): the model says why the table has no rows; the
// component draws the same table either way.
describe('the table placeholder (one adaptive layout)', () => {
  it('is null with rows, empty without accounts, filtered when the filters hide all', () => {
    const accounts = [account('claude:work-a'), account('codex:work-b')];
    expect(toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW).placeholder).toBe(
      null,
    );
    expect(toDashboardModel([], 'underutilization', DEFAULT_FILTERS, NOW).placeholder).toEqual({
      kind: 'empty',
      title: 'No accounts yet',
      hint: 'Add an agent account on the Credentials page to see its limits here.',
    });
    for (const sort of ['underutilization', 'provider'] as const) {
      const filtered = toDashboardModel(
        accounts,
        sort,
        { ...DEFAULT_FILTERS, state: 'signed_out' },
        NOW,
      );
      expect(filtered.shownAccounts).toBe(0);
      expect(filtered.placeholder?.kind).toBe('filtered');
    }
  });

  it('builds the pending page with an empty, quiet view line, never a guessed origin', () => {
    for (const phase of ['loading', 'unavailable'] as const) {
      const model = toPendingDashboardModel(phase);
      expect(model.placeholder?.kind).toBe(phase);
      expect(model.groups).toEqual([]);
      expect(model.totalAccounts).toBe(0);
      expect(model.syncLine).toBeNull();
      expect(model.viewLine).toEqual({ origin: 'pending', tone: 'info', banner: false, text: '' });
    }
    expect(toPendingDashboardModel('unavailable').placeholder?.hint).toBe(
      'The list could not be read; the page keeps trying.',
    );
  });
});

// =============================================================================
// AL48: accounts with no 5-hour limit (spec § "Accounts with no 5-hour limit")
// =============================================================================

describe('account-limits view model binds a verified account on its weekly limit alone (AL48)', () => {
  /**
   * The vectors `ah_account_limits::pacing_with`, `limit_etas_with`,
   * `depletion_key_with` and the terminal surfaces' order and 5h cell are
   * tested against too. Each account carries its served `five_hour_limit`
   * (`null`: a server that predates AL48) and, for an absent account, the
   * superseded 5-hour row a hub that predates AL48 would still serve, so that
   * leaving it out is what is checked. The `derivation` vectors are the
   * server's rule; the page reads the served state and never derives it.
   */
  interface AbsentVectorAccount {
    account_id: string;
    limit_provider: string;
    plan_tier: string | null;
    five_hour_limit: AccountFiveHourLimit | null;
    windows: Array<Partial<AccountLimitWindow>>;
    expected: {
      pacing: {
        state: string;
        score: number | null;
        used_fraction: number | null;
        expected_fraction: number | null;
        depleted_window: string | null;
        nearest_reset_at_ms: number | null;
        basis: string;
      };
      limit_eta: {
        rolling_5h: { state: string; at_ms: number | null } | null;
        weekly: { state: string; at_ms: number | null } | null;
      };
      depleted_group: 'weekly' | 'five_hour' | null;
      weekly_remaining_percent: number | null;
      plan: { tier: string; label: string | null };
      verified: boolean | null;
      five_hour_cell: 'no_cap' | 'bar';
    };
  }
  interface AbsentVector {
    name: string;
    accounts: AbsentVectorAccount[];
    expected: {
      underutilization: string[];
      provider: Array<{ limit_provider: string; accounts: string[] }>;
    };
  }
  const absentFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/pacing/five_hour_limit_vectors.json',
  );
  const absentVectors = JSON.parse(readFileSync(absentFile, 'utf8')) as {
    now_ms: number;
    vectors: AbsentVector[];
  };

  const near = (actual: number | null, expected: number | null, label: string) => {
    if (expected === null) {
      expect(actual, label).toBeNull();
    } else {
      expect(actual, label).not.toBeNull();
      expect(Math.abs((actual ?? NaN) - expected), label).toBeLessThan(1e-9);
    }
  };

  /** The account as a current server serves it, `plan` built from the expected tier and label. */
  const served = (row: AbsentVectorAccount): AccountLimits =>
    account(
      row.account_id,
      {
        limit_provider: row.limit_provider,
        plan_tier: row.plan_tier,
        ...(row.five_hour_limit ? { five_hour_limit: row.five_hour_limit } : {}),
        plan: {
          tier: row.expected.plan.tier,
          label: row.expected.plan.label,
          ...(row.plan_tier ? { raw_tier: row.plan_tier } : {}),
        },
      },
      row.windows.map(fields => window({ label: null, ...fields })),
    );

  it('agrees with the server rule on every account of every shared AL48 vector', () => {
    expect(absentVectors.now_ms).toBe(NOW);
    expect(absentVectors.vectors.length).toBeGreaterThanOrEqual(1);
    let absentSeen = 0;
    for (const vector of absentVectors.vectors) {
      for (const row of vector.accounts) {
        const label = `${vector.name}: ${row.account_id}`;
        const expected = row.expected;
        const windows = row.windows.map(fields => window({ label: null, ...fields }));
        const limit = row.five_hour_limit;

        const pacing = pacingOf(windows, NOW, limit);
        expect(pacing.state, label).toBe(expected.pacing.state);
        near(pacing.score, expected.pacing.score, `${label}: score`);
        near(pacing.usedFraction, expected.pacing.used_fraction, `${label}: used`);
        near(pacing.expectedFraction, expected.pacing.expected_fraction, `${label}: expected`);
        expect(pacing.depletedWindow, label).toBe(expected.pacing.depleted_window);
        expect(pacing.nearestResetAtMs, label).toBe(expected.pacing.nearest_reset_at_ms);
        expect(pacing.basis, label).toBe(expected.pacing.basis);

        const etas = limitEtasOf(windows, NOW, limit);
        for (const kind of ['rolling_5h', 'weekly'] as const) {
          const want = expected.limit_eta[kind];
          const got = etas[kind];
          expect(
            got === null ? null : { state: got.state, at_ms: got.atMs },
            `${label}: ${kind}`,
          ).toEqual(want);
        }

        const key = depletionKeyOf(windows, NOW, limit);
        const group = key.group === 'rolling_5h' ? 'five_hour' : key.group;
        expect(group, `${label}: group`).toBe(expected.depleted_group);
        expect(key.weeklyRemainingPercent, `${label}: weekly remaining`).toBe(
          expected.weekly_remaining_percent,
        );

        // The row: the 5h cell, the plan line, the verified note, the pace line.
        const card = toAccountCardModel(served(row), NOW, UTC);
        if (expected.five_hour_cell === 'no_cap') {
          absentSeen += 1;
          expect(card.fiveHour, `${label}: no bar`).toBeNull();
          expect(card.noFiveHourCap, label).toEqual({
            label: NO_FIVE_HOUR_CAP_LABEL,
            title: NO_FIVE_HOUR_CAP_TITLE,
          });
          // No meter of the superseded row in the detail either.
          expect(
            card.meters.some(meter => meter.key === 'rolling_5h:'),
            `${label}: no 5h meter`,
          ).toBe(false);
        } else {
          expect(card.fiveHour, `${label}: bar`).not.toBeNull();
          expect(card.noFiveHourCap, label).toBeNull();
        }
        expect(card.planLabel, `${label}: plan`).toBe(
          expected.plan.label === null ? null : `Claude · ${expected.plan.label}`,
        );
        expect(
          card.fiveHourLimitNote?.startsWith('Verified: no 5-hour limit') ?? false,
          label,
        ).toBe(expected.verified === true);
        expect(card.pacingLabel.endsWith('ideal pace (weekly)'), `${label}: pace line`).toBe(
          expected.pacing.basis === 'weekly' && expected.pacing.state === 'paced',
        );
      }

      // Both orders, the default one through the dashboard's single group.
      const accounts = vector.accounts.map(served);
      expect(
        sortAccounts(accounts, 'underutilization', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.underutilization);
      const flat = toDashboardModel(accounts, 'underutilization', DEFAULT_FILTERS, NOW, UTC);
      expect(
        flat.groups[0]!.cards.map(card => card.accountId),
        vector.name,
      ).toEqual(vector.expected.underutilization);
      expect(
        sortAccounts(accounts, 'provider', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.provider.flatMap(group => group.accounts));
      const grouped = toDashboardModel(accounts, 'provider', DEFAULT_FILTERS, NOW, UTC);
      expect(
        grouped.groups.map(g => ({
          limit_provider: g.provider,
          accounts: g.cards.map(card => card.accountId),
        })),
        vector.name,
      ).toEqual(vector.expected.provider);
    }
    expect(absentSeen).toBeGreaterThanOrEqual(2);
  });

  const absent: AccountFiveHourLimit = {
    state: 'absent',
    verified: true,
    evidence: {
      signal: 'usage_api',
      verdict: 'absent',
      source: 'provider_api',
      observed_at_ms: NOW - 12 * MINUTE,
      device_id: 'device-a',
    },
  };
  const weeklyWindow = (used: number, overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      window_kind: 'weekly',
      used_percent: used,
      reset_at_ms: NOW + 5 * DAY,
      window_seconds: 604_800,
      ...overrides,
    });

  it('never reads the superseded 5-hour row: nearest reset, soonest available, stale filter', () => {
    const superseded = window({
      used_percent: 95,
      reset_at_ms: NOW + HOUR,
      freshness: 'stale',
    });
    const verified = account('claude:verified', { five_hour_limit: absent }, [
      superseded,
      weeklyWindow(20),
    ]);
    const capped = account('claude:capped', {}, [
      window({ used_percent: 30, reset_at_ms: NOW + 3 * HOUR }),
      weeklyWindow(20),
    ]);
    // Its 5-hour reset is not a reset: the capped account's comes first.
    expect(sortAccounts([verified, capped], 'nearest_reset', NOW).map(a => a.account_id)).toEqual([
      'claude:capped',
      'claude:verified',
    ]);
    // The peak share is the weekly 20 %, not the superseded 95 %.
    expect(peakUsedPercentAt(verified, NOW)).toBe(20);
    // A stale superseded row does not make the account stale.
    expect(filterAccounts([verified], { provider: 'all', state: 'stale' }, NOW)).toEqual([]);
  });

  it('never puts a verified account in the 5h-depleted group, whatever the superseded row reads', () => {
    const exhausted = window({ used_percent: 100, status: 'limited', reset_at_ms: NOW + HOUR });
    const windows = [exhausted, weeklyWindow(40)];
    // Before AL48 (or with the state unknown) the 5-hour row decides the group.
    expect(depletionKeyOf(windows, NOW).group).toBe('rolling_5h');
    expect(depletionKeyOf(windows, NOW, absent)).toEqual({
      group: null,
      resetAtMs: null,
      weeklyRemainingPercent: 60,
    });
    expect(pacingOf(windows, NOW, absent)).toMatchObject({
      state: 'paced',
      depletedWindow: null,
      basis: 'weekly',
    });
    // Weekly-depleted only when the weekly window is, by its reset.
    const weeklyOut = weeklyWindow(100, { status: 'limited', reset_at_ms: NOW + DAY });
    expect(depletionKeyOf([exhausted, weeklyOut], NOW, absent)).toEqual({
      group: 'weekly',
      resetAtMs: NOW + DAY,
      weeklyRemainingPercent: 0,
    });
    // In both orders it ranks among the accounts that are not depleted.
    const verified = account('claude:verified', { five_hour_limit: absent }, windows);
    const fiveOut = account('claude:five-out', {}, [
      window({ used_percent: 100, status: 'limited', reset_at_ms: NOW + 2 * HOUR }),
      weeklyWindow(90),
    ]);
    for (const sort of ['underutilization', 'provider'] as const) {
      expect(
        sortAccounts([fiveOut, verified], sort, NOW).map(a => a.account_id),
        sort,
      ).toEqual(
        sort === 'provider'
          ? // The depleted groups first in the by-provider order.
            ['claude:five-out', 'claude:verified']
          : ['claude:verified', 'claude:five-out'],
      );
    }
  });

  it('words the cell, the evidence and the weekly pace; signals_disagree reads as before', () => {
    const verified = account('claude:verified', { five_hour_limit: absent }, [
      window({ used_percent: 90 }),
      weeklyWindow(10),
    ]);
    const card = toAccountCardModel(verified, NOW, UTC);
    expect(card.noFiveHourCap).toEqual({
      label: 'No 5h cap',
      title: 'No 5-hour limit: verified account; the weekly limit is the only one',
    });
    expect(card.fiveHourLimitNote).toBe('Verified: no 5-hour limit (usage API, 12m ago)');
    expect(card.pacing.basis).toBe('weekly');
    expect(card.pacingLabel).toMatch(/^\d+\.\d{2}× ideal pace \(weekly\)$/);
    expect(
      fiveHourLimitNote(
        { ...absent, evidence: { ...absent.evidence!, signal: 'usage_page' } },
        NOW,
      ),
    ).toBe('Verified: no 5-hour limit (usage page, 12m ago)');
    expect(fiveHourLimitNote({ state: 'absent', verified: true }, NOW)).toBe(
      'Verified: no 5-hour limit',
    );
    // Worded as the terminal surfaces word it
    // (`dense::five_hour_limit_detail`): absent but not served verified says
    // so, and a signal this version does not know is never echoed.
    expect(fiveHourLimitNote({ state: 'absent', verified: null }, NOW)).toBe('5-hour limit: none');
    expect(
      fiveHourLimitNote(
        { ...absent, evidence: { ...absent.evidence!, signal: 'invented_future_signal' } },
        NOW,
      ),
    ).toBe('Verified: no 5-hour limit (other signal, 12m ago)');
    expect(pacingLabel({ ...card.pacing, state: 'unknown', score: null })).toBe(
      'unknown (no weekly reading)',
    );

    // Disagreeing signals: the 5-hour bar, its ETA and the 5-hour pace as
    // before AL48, and a detail line that says so.
    const disagree = account(
      'claude:disagree',
      { five_hour_limit: { state: 'unknown', reason: 'signals_disagree', verified: null } },
      [window({ used_percent: 90 }), weeklyWindow(10)],
    );
    const before = account('claude:disagree', {}, [window({ used_percent: 90 }), weeklyWindow(10)]);
    const disagreeCard = toAccountCardModel(disagree, NOW, UTC);
    const beforeCard = toAccountCardModel(before, NOW, UTC);
    expect(disagreeCard.fiveHour).toEqual(beforeCard.fiveHour);
    expect(disagreeCard.fiveHour).not.toBeNull();
    expect(disagreeCard.noFiveHourCap).toBeNull();
    expect(disagreeCard.pacing).toEqual(beforeCard.pacing);
    expect(disagreeCard.pacing.basis).toBe('rolling_5h');
    expect(disagreeCard.fiveHourLimitNote).toBe('5-hour limit: signals disagree');
    expect(beforeCard.fiveHourLimitNote).toBeNull();
  });

  it('shows no 5-hour-limit marker a hub that predates AL48 serves as an other window', () => {
    // Such a hub serves the marker row as an ordinary `other` window and no
    // `five_hour_limit`: the page shows no meter for it, never counts it as
    // the newest reading, and reads the account exactly as without it.
    const marker = window({
      window_kind: 'other',
      scope: 'five_hour_limit/api',
      label: 'absent',
      used_percent: null,
      reset_at_ms: null,
      observed_at_ms: NOW,
    });
    const plain = account('claude:mixed', {}, [window({ used_percent: 40 }), weeklyWindow(10)]);
    const mixed = { ...plain, windows: [...plain.windows, marker] };
    expect(isFiveHourLimitMarker(marker)).toBe(true);
    expect(shownWindows(mixed)).toEqual(plain.windows);
    const card = toAccountCardModel(mixed, NOW, UTC);
    const before = toAccountCardModel(plain, NOW, UTC);
    expect(card.meters).toEqual(before.meters);
    expect(card.provenance).toEqual(before.provenance);
    expect(card.pacing).toEqual(before.pacing);
    expect(card.fiveHour).toEqual(before.fiveHour);
  });

  it('applies the five_hour_limit a window_updated carries, and keeps it when the event has none', () => {
    const verified = account('claude:verified', { five_hour_limit: absent }, [weeklyWindow(10)]);
    const state = stateFromList({ accounts: [verified], now_ms: NOW } as AccountLimitsList, NOW);
    // A 5-hour reading after the verdict flips the account back to present.
    const reading = window({ used_percent: 30, observed_at_ms: NOW + MINUTE });
    const flipped = applyWindowUpdated(
      state,
      {
        account_id: 'claude:verified',
        availability: verified.availability,
        window: reading,
        five_hour_limit: {
          state: 'present',
          verified: false,
          evidence: { ...absent.evidence!, signal: 'window', verdict: 'present' },
        },
        now_ms: NOW + MINUTE,
      },
      NOW + MINUTE,
    );
    const after = flipped.state.accounts[0]!;
    expect(after.five_hour_limit?.state).toBe('present');
    const card = toAccountCardModel(after, NOW + MINUTE, UTC);
    expect(card.noFiveHourCap).toBeNull();
    expect(card.fiveHour?.percent).toBe(30);
    expect(card.pacing.basis).toBe('rolling_5h');
    // The input state is not modified.
    expect(state.accounts[0]!.five_hour_limit?.state).toBe('absent');

    // An event without the field (an older server) keeps the served state.
    const kept = applyWindowUpdated(
      state,
      {
        account_id: 'claude:verified',
        availability: verified.availability,
        window: weeklyWindow(12),
        now_ms: NOW,
      },
      NOW,
    );
    expect(kept.state.accounts[0]!.five_hour_limit).toEqual(absent);
  });

  it('replaces the plan from a credentials_updated, and drops it when the event has none', () => {
    const ultra = account('claude:ultra', {
      plan_tier: 'max',
      plan: { tier: 'unknown', label: 'Max or Ultra', raw_tier: 'max' },
    });
    expect(toAccountCardModel(ultra, NOW).planLabel).toBe('Claude · Max or Ultra');
    const state = stateFromList({ accounts: [ultra], now_ms: NOW } as AccountLimitsList, NOW);
    const update = {
      account_id: 'claude:ultra',
      signed_in: 'signed_in',
      plan_tier: 'max_20x',
      availability: ultra.availability,
      credentials: [],
      now_ms: NOW,
    };
    const { state: updated } = applyCredentialsUpdated(
      state,
      { ...update, plan: { tier: 'ultra', label: 'Ultra', raw_tier: 'max_20x' } },
      NOW,
    );
    expect(updated.accounts[0]?.plan).toEqual({
      tier: 'ultra',
      label: 'Ultra',
      raw_tier: 'max_20x',
    });
    expect(toAccountCardModel(updated.accounts[0]!, NOW).planLabel).toBe('Claude · Ultra');
    // From a server that predates AL48: the stale plan is dropped, and the
    // row falls back to the raw plan tier.
    const { state: older } = applyCredentialsUpdated(updated, update, NOW);
    expect(older.accounts[0]?.plan).toBeUndefined();
    expect(toAccountCardModel(older.accounts[0]!, NOW).planLabel).toBeNull();
  });
});

// =============================================================================
// AL51: a rolled-over window shows its reset time only
// =============================================================================

describe('a rolled-over window shows its reset time only (AL51)', () => {
  const orderFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/pacing/order_vectors.json',
  );
  const orderVectors = JSON.parse(readFileSync(orderFile, 'utf8')) as {
    now_ms: number;
    vectors: Array<{
      name: string;
      accounts: Array<{
        account_id: string;
        limit_provider: string;
        windows: Array<Partial<AccountLimitWindow>>;
      }>;
      expected: {
        underutilization: string[];
        provider: Array<{ provider: string; accounts: string[] }>;
      };
    }>;
  };

  // 12:00 UTC; the 5-hour window reset at 11:05 and was read at 09:30 (85 % then).
  const rolled5h = (overrides: Partial<AccountLimitWindow> = {}) =>
    window({
      used_percent: 85,
      status: 'warning',
      used: 42.5,
      limit_value: 50,
      unit: 'messages',
      reset_at_ms: NOW - 55 * MINUTE,
      observed_at_ms: NOW - 150 * MINUTE,
      ...overrides,
    });

  it('gives a reset-only bar model with no share, no marker and no ETA', () => {
    const fresh = window({
      window_kind: 'weekly',
      used_percent: 40,
      reset_at_ms: NOW + 3 * DAY,
      window_seconds: 604_800,
    });
    const rolledAccount = account(
      'claude:rolled-a',
      {
        // Held by the 5-hour window until its reset, which has passed.
        availability: {
          state: 'at',
          available_at_ms: NOW - 55 * MINUTE,
          reason: null,
          stale: false,
        },
      },
      [rolled5h(), fresh],
    );
    const card = toAccountCardModel(rolledAccount, NOW, UTC);
    expect(card.fiveHour).toEqual({
      kind: 'reset',
      key: 'rolling_5h',
      label: '5h',
      percent: null,
      percentLabel: null,
      resetLabel: 'reset at 11:05',
      expectedPercent: null,
      pace: 'unknown',
      tone: 'unknown',
      resetIn: null,
      resetAt: '11:05',
      description: '5h limit reset at 11:05; not read since',
      eta: null,
    });
    // The fresh weekly window beside it keeps its bar.
    expect(card.weekly).toMatchObject({ kind: 'bar', percent: 40, resetLabel: null });
    expect(card.weekly?.eta).not.toBeNull();
    // Nothing on the card shows a presumed share.
    expect(JSON.stringify(card)).not.toContain('presumed');
    // The detail keeps the reset line, with no share and no counts.
    const meter = card.meters.find(m => m.key === 'rolling_5h:')!;
    expect(meter).toMatchObject({
      display: 'reset',
      percentLabel: '',
      barPercent: null,
      usedLabel: null,
      resetLabel: 'reset 11:05 — not observed since',
    });
    // The account is still available now: the availability keeps the presumed reset.
    expect(availabilityAt(rolledAccount, NOW).state).toBe('now');
    expect(card.availability.label).toBe('Available now');
    // An earlier day reads the friendly weekday form.
    const weekly = toLimitBarModel(
      [
        window({
          window_kind: 'weekly',
          used_percent: 100,
          status: 'limited',
          reset_at_ms: NOW - 2 * DAY - 150 * MINUTE,
          observed_at_ms: NOW - 3 * DAY,
          window_seconds: 604_800,
        }),
      ],
      'weekly',
      NOW,
      UTC,
    )!;
    expect(weekly.resetLabel).toBe('reset at Mon 09:30');
    expect(weekly.description).toBe('Weekly limit reset at Mon 09:30; not read since');
    // A server that said rolled_over without a reset time.
    expect(
      toLimitBarModel(
        [window({ freshness: 'rolled_over', reset_at_ms: null, used_percent: 0 })],
        'rolling_5h',
        NOW,
        UTC,
      ),
    ).toMatchObject({ kind: 'reset', resetLabel: 'reset since' });
    // The Credentials page's summary says the same words.
    expect(
      toLimitsSummaryModel(
        {
          account_id: 'claude:rolled-a',
          availability: { state: 'now', available_at_ms: null, reason: null, stale: false },
          worst_window: rolled5h({ freshness: 'rolled_over', used_percent: 0, status: 'unknown' }),
          no_limit_source: false,
        },
        NOW,
        UTC,
      ).worstWindow,
    ).toMatchObject({ label: '5-hour', percentLabel: 'reset at 11:05' });
  });

  it('turns a window that rolls over while the page is open into the reset-only cell', () => {
    const open = window({ used_percent: 85, reset_at_ms: NOW + MINUTE });
    const before = toLimitBarModel([open], 'rolling_5h', NOW, UTC)!;
    expect(before).toMatchObject({ kind: 'bar', percent: 85, resetLabel: null });
    const after = toLimitBarModel([open], 'rolling_5h', NOW + 2 * MINUTE, UTC)!;
    expect(after).toMatchObject({
      kind: 'reset',
      percent: null,
      percentLabel: null,
      eta: null,
      resetLabel: 'reset at 12:01',
      description: '5h limit reset at 12:01; not read since',
    });
  });

  it('keeps the presumed 0 for the availability and every order', () => {
    // The pacing reads the rolled window at 0 %: the most underutilized.
    expect(pacingOf([rolled5h()], NOW)).toMatchObject({ state: 'paced', score: 0 });
    const rolled = account('claude:rolled', {}, [rolled5h()]);
    const paced = account('claude:a-paced', {}, [
      window({ used_percent: 10, reset_at_ms: NOW + 150 * MINUTE }),
    ]);
    const unread = account('claude:b-unread', {}, [
      window({ window_kind: 'weekly', used_percent: null, status: 'unknown', reset_at_ms: null }),
    ]);
    expect(
      sortAccounts([unread, paced, rolled], 'underutilization', NOW).map(a => a.account_id),
    ).toEqual(['claude:rolled', 'claude:a-paced', 'claude:b-unread']);
    // Every shared order vector keeps its order, its rolled-over windows
    // drawn as reset-only cells.
    expect(orderVectors.now_ms).toBe(NOW);
    let rolledSeen = 0;
    for (const vector of orderVectors.vectors) {
      const accounts = vector.accounts.map(row =>
        account(
          row.account_id,
          { limit_provider: row.limit_provider },
          row.windows.map(fields => window({ label: null, ...fields })),
        ),
      );
      for (const listed of accounts) {
        const card = toAccountCardModel(listed, NOW, UTC);
        for (const bar of [card.fiveHour, card.weekly]) {
          if (bar === null) continue;
          const shown = listed.windows.find(w => w.window_kind === bar.key && w.scope === '')!;
          const rolledOver = windowFreshnessAt(shown, NOW) === 'rolled_over';
          if (rolledOver) rolledSeen += 1;
          expect(bar.kind, `${vector.name}: ${listed.account_id}`).toBe(
            rolledOver ? 'reset' : 'bar',
          );
        }
      }
      expect(
        sortAccounts(accounts, 'underutilization', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.underutilization);
      expect(
        sortAccounts(accounts, 'provider', NOW).map(a => a.account_id),
        vector.name,
      ).toEqual(vector.expected.provider.flatMap(group => group.accounts));
    }
    expect(rolledSeen).toBeGreaterThan(0);
  });
});

// =============================================================================
// MAS-AREQ7: the weekly reset and the unspent share
// =============================================================================

describe('weekly expiry (MAS-AREQ7)', () => {
  interface ExpiryVector {
    name: string;
    windows: Partial<AccountLimitWindow>[];
    expected: {
      reset_at_ms: number;
      unspent_share: number | null;
      days_to_reset: number | null;
      bucket: string;
    } | null;
  }
  const vectorsFile = resolve(
    process.cwd(),
    '../../crates/ah-account-limits/tests/fixtures/expiry/vectors.json',
  );
  const shared = JSON.parse(readFileSync(vectorsFile, 'utf8')) as {
    now_ms: number;
    vectors: ExpiryVector[];
  };

  it('agrees with the server rule on every shared vector', () => {
    expect(shared.vectors.length).toBeGreaterThanOrEqual(10);
    for (const vector of shared.vectors) {
      const windows = vector.windows.map(fields => window({ label: null, ...fields }));
      const read = weeklyExpiryOf(windows, shared.now_ms);
      if (vector.expected === null) {
        expect(read, vector.name).toBeNull();
        continue;
      }
      expect(read, vector.name).not.toBeNull();
      expect(read!.resetAtMs, `${vector.name}: reset`).toBe(vector.expected.reset_at_ms);
      if (vector.expected.unspent_share === null) {
        expect(read!.unspentShare, `${vector.name}: unspent`).toBeNull();
      } else {
        expect(read!.unspentShare, `${vector.name}: unspent`).toBeCloseTo(
          vector.expected.unspent_share,
          9,
        );
      }
      if (vector.expected.days_to_reset === null) {
        expect(read!.daysToReset, `${vector.name}: days`).toBeNull();
      } else {
        expect(read!.daysToReset, `${vector.name}: days`).toBeCloseTo(
          vector.expected.days_to_reset,
          9,
        );
      }
      expect(read!.bucket, `${vector.name}: bucket`).toBe(vector.expected.bucket);
    }
  });

  it('buckets the days to the reset by the metric ranges', () => {
    expect(DAYS_TO_RESET_BUCKETS).toEqual(['0-1', '1-2', '2-4', '4-7', 'unknown']);
    for (const [days, bucket] of [
      [0.01, '0-1'],
      [1, '1-2'],
      [2, '2-4'],
      [4, '4-7'],
      [9, '4-7'],
      [0, 'unknown'],
      [-1, 'unknown'],
      [null, 'unknown'],
      [Number.NaN, 'unknown'],
    ] as const) {
      expect(daysToResetBucket(days), String(days)).toBe(bucket);
    }
    expect(formatDaysToReset(3.5)).toBe('3d 12h');
    expect(formatDaysToReset(0.25)).toBe('6h 0m');
    expect(formatDaysToReset(0.01)).toBe('14m');
  });

  it('shows the weekly reset and the unspent share, from the weekly window only', () => {
    const weeklyWindow = window({
      window_kind: 'weekly',
      used_percent: 30,
      reset_at_ms: NOW + 3 * DAY + 12 * HOUR,
      window_seconds: 604_800,
    });
    // The 5-hour window resets in an hour: it must not stand in for the weekly reset.
    const fiveHourWindow = window({ used_percent: 90, reset_at_ms: NOW + HOUR });
    const decided = account('claude:work', {}, [fiveHourWindow, weeklyWindow]);
    const card = toAccountCardModel(decided, NOW, UTC);
    expect(card.expiry.weekly?.bucket).toBe('2-4');
    expect(card.expiry.weeklyResetLabel).toMatch(/^Weekly reset .+ \(in 3d 12h\)$/);
    expect(card.expiry.unspentLabel).toBe('70% unspent');

    // No weekly window: nothing is invented.
    const without = toExpiryModel(
      account('claude:no-weekly', {}, [fiveHourWindow]),
      NOW,
      UTC.clock,
    );
    expect(without.weekly).toBeNull();
    expect(without.weeklyResetLabel).toBe('Weekly reset unknown');
    expect(without.unspentLabel).toBe('unspent share unknown');
    // A rolled-over window says so rather than a countdown to a passed reset.
    const rolled = window({
      window_kind: 'weekly',
      used_percent: 0,
      status: 'unknown',
      freshness: 'rolled_over',
      reset_at_ms: NOW - HOUR,
    });
    expect(
      toExpiryModel(account('claude:rolled', {}, [rolled]), NOW, UTC.clock).weeklyResetLabel,
    ).toBe('Weekly window rolled over');
  });
});

// =============================================================================
// EWS10: whether the weekly-reset ordering decided the latest binding
// =============================================================================

describe('latest binding (EWS10)', () => {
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
    expect('latest_binding' in fixtures[2]!).toBe(false);
    const [a, b, c] = fixtures.map(fixture => toAccountCardModel(fixture, NOW, UTC));

    // true: "ordering decided this binding" and the reason, beside the weekly reset and the unspent share.
    expect(a!.expiry.weeklyResetLabel).toMatch(/^Weekly reset .+ \(in 3d 12h\)$/);
    expect(a!.expiry.unspentLabel).toBe('70% unspent');
    expect(ORDERING_DECIDED_LABEL).toBe('ordering decided this binding');
    expect(a!.expiry.binding).toEqual({
      orderingDecided: true,
      orderingLabel: 'ordering decided this binding',
      reason: 'policy',
      reasonLabel: 'reason: policy',
      atMs: NOW - 5 * MINUTE,
    });

    // false: the reason alone.
    expect(b!.expiry.unspentLabel).toBe('70% unspent');
    expect(b!.expiry.binding).toEqual({
      orderingDecided: false,
      orderingLabel: null,
      reason: 'load_fallback',
      reasonLabel: 'reason: load fallback',
      atMs: NOW - 2 * MINUTE,
    });

    // absent: nothing, while the weekly reset and the unspent share stay as they were.
    expect(c!.expiry.binding).toBeNull();
    expect(c!.expiry.weeklyResetLabel).toBe(a!.expiry.weeklyResetLabel);
    expect(c!.expiry.unspentLabel).toBe('70% unspent');

    // A served `null` (never sent by the contract, which omits the member) reads as absent.
    const nulled = { ...fixtures[2]!, latest_binding: null } as unknown as AccountLimits;
    expect(toExpiryModel(nulled, NOW, UTC.clock).binding).toBeNull();
    // A reason the proxy host did not state is not shown as an empty string.
    expect(
      toExpiryModel(
        account('claude:account-d', { latest_binding: { ...decided, reason: '  ' } }, [
          weeklyWindow,
        ]),
        NOW,
        UTC.clock,
      ).binding?.reasonLabel,
    ).toBe('reason not stated');
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  formatCountdown,
  sessionAccountBadges,
  type SessionAccountAffinity,
} from './session-account-affinity-vm';

const NOW_MS = 1_700_000_000_000;

const affinity = (overrides: Partial<SessionAccountAffinity> = {}): SessionAccountAffinity => ({
  associatedAccount: 'company-a-primary',
  effectiveAllowedAccounts: ['company-a-primary', 'company-a-backup'],
  ...overrides,
});

describe('formatCountdown', () => {
  it('renders hours as hours, not as minutes', () => {
    // A 5-hour limit makes this the common case; a minutes-only format would
    // print this as 252m.
    expect(formatCountdown(4 * 3600 + 12 * 60)).toBe('4h 12m');
    expect(formatCountdown(3600)).toBe('1h 00m');
  });

  it('renders the named 480 s case', () => {
    expect(formatCountdown(480)).toBe('8m 00s');
  });

  it('never renders a negative countdown', () => {
    expect(formatCountdown(-30)).toBe('0s');
  });
});

describe('sessionAccountBadges', () => {
  it('shows the bound account and the permitted set', () => {
    const badges = sessionAccountBadges(affinity(), NOW_MS);
    expect(badges.account).toBe('company-a-primary');
    expect(badges.permitted).toEqual(['company-a-primary', 'company-a-backup']);
    expect(badges.waiting).toBeUndefined();
    expect(badges.switchedFrom).toBeUndefined();
  });

  it('derives the countdown from the reset instant, not the reported remainder', () => {
    // `remainingSeconds` is deliberately stale here: a view that trusted it
    // would print 8m 00s an hour after the response was built.
    const waiting = affinity({
      rateLimitWait: {
        account: 'company-a-primary',
        resetAtMs: NOW_MS + 480 * 1000,
        remainingSeconds: 480,
      },
    });
    expect(sessionAccountBadges(waiting, NOW_MS).waiting).toBe(
      'waiting on company-a-primary 8m 00s',
    );
    expect(sessionAccountBadges(waiting, NOW_MS + 300 * 1000).waiting).toBe(
      'waiting on company-a-primary 3m 00s',
    );
  });

  it('shows a switch trail only once the session has actually moved', () => {
    const launchOnly = affinity({
      accountLineage: [{ account: 'company-a-primary', reason: 'launch', atMs: NOW_MS }],
    });
    expect(sessionAccountBadges(launchOnly, NOW_MS).switchedFrom).toBeUndefined();

    const switched = affinity({
      associatedAccount: 'company-a-backup',
      accountLineage: [
        { account: 'company-a-primary', reason: 'launch', atMs: NOW_MS - 1000 },
        { account: 'company-a-backup', reason: 'rate-limit', atMs: NOW_MS },
      ],
    });
    const badges = sessionAccountBadges(switched, NOW_MS);
    expect(badges.account).toBe('company-a-backup');
    expect(badges.switchedFrom).toBe('company-a-primary');
  });

  it('renders nothing for a session on ambient credentials', () => {
    expect(sessionAccountBadges(undefined, NOW_MS)).toEqual({});
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session account affinity for the session views (`RAR6`): the account a
 * session is bound to, the account it switched away from, and a live countdown
 * while it waits out a 5-hour provider limit.
 *
 * Shapes mirror `SessionView.accountAffinity` from the REST contract, so a
 * response deserialises straight into them.
 */

import { format, t } from '../l10n';

/** One step of a session's account lineage. */
export interface SessionAccountSwitch {
  account: string;
  reason?: string;
  atMs: number;
}

/** A live 5-hour limit wait. */
export interface SessionRateLimitWait {
  account: string;
  /**
   * When the limit resets. Authoritative: the countdown is derived from this
   * on every render, so a tab left open does not freeze.
   */
  resetAtMs: number;
  /**
   * Seconds left when the server built the view. Present for a reader that
   * only prints it once -- never the source of a ticking countdown, because it
   * is stale the moment it arrives.
   */
  remainingSeconds: number;
}

/** `SessionView.accountAffinity`. */
export interface SessionAccountAffinity {
  associatedAccount?: string;
  accountLineage?: SessionAccountSwitch[];
  effectiveAllowedAccounts?: string[];
  rateLimitWait?: SessionRateLimitWait;
}

/** What a session view renders. */
export interface SessionAccountBadges {
  /** The bound account, when the session has one. */
  account?: string;
  /** The account it switched away from, for an audit trail. */
  switchedFrom?: string;
  /** The waiting badge, e.g. `waiting on company-a-primary 8m 00s`. */
  waiting?: string;
  /** The accounts its policy permits, for a tooltip. */
  permitted?: string[];
}

/**
 * A countdown, rendered so hours read as hours.
 *
 * The 5-hour limit means the remainder is routinely hours, so a minutes-only
 * format would print four hours as `252m`.
 */
export const formatCountdown = (totalSeconds: number): string => {
  const whole = Math.max(0, Math.floor(totalSeconds));
  const wholeHours = Math.floor(whole / 3600);
  const wholeMinutes = Math.floor((whole % 3600) / 60);
  const wholeSeconds = whole % 60;
  // The numbers are passed as strings, already padded, so the messages show
  // them as they are rather than through number formatting.
  if (wholeHours > 0) {
    const hours = String(wholeHours);
    const minutes = String(wholeMinutes).padStart(2, '0');
    return format(
      t({
        comment: 'A countdown. hours: whole hours; minutes: two digits',
      })`${hours}h ${minutes}m`,
    );
  }
  if (wholeMinutes > 0) {
    const minutes = String(wholeMinutes);
    const seconds = String(wholeSeconds).padStart(2, '0');
    return format(
      t({
        comment: 'A countdown. minutes: whole minutes; seconds: two digits',
      })`${minutes}m ${seconds}s`,
    );
  }
  const seconds = String(wholeSeconds);
  return format(t({ comment: 'A countdown. seconds: whole seconds' })`${seconds}s`);
};

/**
 * The badges for `affinity` as of `nowMs`.
 *
 * A lineage of one entry yields no `switchedFrom`: that entry is the launch
 * binding rather than a switch, and a trail implies movement. An absent
 * affinity yields an empty object, so a session on ambient credentials renders
 * exactly as it did before this existed.
 */
export const sessionAccountBadges = (
  affinity: SessionAccountAffinity | undefined,
  nowMs: number,
): SessionAccountBadges => {
  if (!affinity) {
    return {};
  }
  const badges: SessionAccountBadges = {};
  if (affinity.associatedAccount) {
    badges.account = affinity.associatedAccount;
  }
  const lineage = affinity.accountLineage ?? [];
  if (lineage.length > 1) {
    const previous = lineage[lineage.length - 2];
    if (previous) {
      badges.switchedFrom = previous.account;
    }
  }
  if (affinity.rateLimitWait) {
    const wait = affinity.rateLimitWait;
    const remaining = Math.max(0, Math.floor((wait.resetAtMs - nowMs) / 1000));
    const account = wait.account;
    const countdown = formatCountdown(remaining);
    badges.waiting = format(
      t({
        comment:
          'A session waiting out a provider rate limit. account: the account name; countdown: time left, e.g. 8m 00s',
      })`waiting on ${account} ${countdown}`,
    );
  }
  if (affinity.effectiveAllowedAccounts?.length) {
    badges.permitted = affinity.effectiveAllowedAccounts;
  }
  return badges;
};

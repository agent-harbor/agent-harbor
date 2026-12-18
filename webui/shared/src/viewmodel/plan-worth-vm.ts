/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { PlanWorthList, PlanWorthRow } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

/**
 * The English marker every surface shows beside a plan priced on an assumed
 * tier (the TUI's cost popup prints the same words). The WebUI shows it
 * localized through {@link planWorthLabel}.
 */
export const ASSUMED_TIER_MARKER = 'assumed tier';

/** The plan's display name: `claude-max` reads as `Claude Max`. */
export function planDisplayName(plan: string): string {
  return plan
    .split('-')
    .map(part => (part.length === 0 ? part : part[0].toUpperCase() + part.slice(1)))
    .join(' ');
}

/** The plan's label, with the assumed-tier marker when the tier is inferred. */
export function planWorthLabel(row: PlanWorthRow): string {
  const name = planDisplayName(row.plan);
  return row.assumed_tier
    ? format(
        t({
          comment:
            'name: a subscription plan name such as Claude Max; the plan was priced on an assumed (inferred) tier',
        })`${name} (assumed tier)`,
      )
    : name;
}

/** A dollar figure rounded to whole dollars, with a thousands separator. */
export function formatUsd(value: number): string {
  return `$${Math.round(value).toLocaleString('en-US')}`;
}

/** The interval as `$low – $high`. */
export function formatInterval(row: PlanWorthRow): string {
  const [low, high] = row.k_interval_90_usd;
  return `${formatUsd(low)} – ${formatUsd(high)}`;
}

/** The worth per dollar of the price, as `2.31x`, or `—` with no price. */
export function formatWorthPerDollar(row: PlanWorthRow): string {
  return row.worth_per_dollar === null ? '—' : `${row.worth_per_dollar.toFixed(2)}x`;
}

/**
 * The listing's rows in display order: by plan, then account. An unpriced
 * account has no row, so the listing is what the server computed.
 */
export function sortedPlanWorthRows(list: PlanWorthList): PlanWorthRow[] {
  return [...list.rows].sort(
    (a, b) => a.plan.localeCompare(b.plan) || a.account_id.localeCompare(b.account_id),
  );
}

/** One listing line's text: the account, plan, worth and basis. */
export function planWorthLine(row: PlanWorthRow): string {
  const worth = formatUsd(row.worth_month_usd);
  const price = formatUsd(row.plan_price_usd_month);
  const ratio = formatWorthPerDollar(row);
  const k = formatUsd(row.k_usd);
  const interval = formatInterval(row);
  // The estimator's state is a machine value, shown as it is.
  const state = row.state;
  const observations = row.observations;
  return [
    row.account_id,
    planWorthLabel(row),
    format(t({ comment: 'worth: a dollar amount such as $3,372' })`worth ${worth}/month`),
    format(t({ comment: 'price: a dollar amount such as $100' })`price ${price}/month`),
    format(t({ comment: 'ratio: worth per dollar of price, such as 2.31x' })`${ratio} per dollar`),
    // English uses the plural for every count here; the plural helper lets a
    // translation choose its own form.
    format(
      tn(
        'K {$k} ({$interval}, {$state}, {$observations} observations)',
        'K {$k} ({$interval}, {$state}, {$observations} observations)',
        { observations, k, interval, state },
        {
          comment:
            'K: the estimated monthly worth constant; k: a dollar amount; interval: its 90% interval such as $520 – $1,316; state: the estimator state (untranslated); observations: number of observations',
        },
      ),
    ),
  ].join(' · ');
}

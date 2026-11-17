/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { PlanWorthList, PlanWorthRow } from '@agent-harbor/rest-client';

/** The marker every surface shows beside a plan priced on an assumed tier. */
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
  return row.assumed_tier ? `${name} (${ASSUMED_TIER_MARKER})` : name;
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
  return [
    row.account_id,
    planWorthLabel(row),
    `worth ${formatUsd(row.worth_month_usd)}/month`,
    `price ${formatUsd(row.plan_price_usd_month)}/month`,
    `${formatWorthPerDollar(row)} per dollar`,
    `K ${formatUsd(row.k_usd)} (${formatInterval(row)}, ${row.state}, ${row.observations} observations)`,
  ].join(' · ');
}

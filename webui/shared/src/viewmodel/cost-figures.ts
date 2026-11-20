/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Presentation of cost figures the server computed (WebUI-PRD.md § Where the
 * figures come from): micro-dollars as `$12.34`, token counts with separators, the
 * `~` mark, and the Show real cost choice of a figure. Holds no price, ledger or
 * occupancy rule. Shared by the status row's chips and the dashboard's compact
 * cost chip.
 */

/** `count` with thousands separators (`68,000`). */
export function formatTokenCount(count: number): string {
  return Math.max(0, Math.round(count))
    .toString()
    .replace(/\B(?=(\d{3})+(?!\d))/g, ',');
}

/**
 * Millionths of a dollar as the status row writes dollars: `$12.34`, with
 * thousands separators from `$1,000.00`, rounded to the cent (halves up, as
 * the TUI's `format_usd`).
 */
export function formatMicroUsd(microUsd: number): string {
  const cents = Math.floor((Math.max(0, microUsd) + 5_000) / 10_000);
  const dollars = formatTokenCount(Math.floor(cents / 100));
  return `$${dollars}.${(cents % 100).toString().padStart(2, '0')}`;
}

/** The mark of a figure that is the API-equivalent although the real one was chosen. */
export const APPROXIMATE_MARK = '~';

/** A window size as people say it: `200K`, `1M`. */
export function formatWindow(tokens: number): string {
  if (tokens >= 1_000_000 && tokens % 1_000_000 === 0) return `${tokens / 1_000_000}M`;
  if (tokens >= 1_000 && tokens % 1_000 === 0) return `${tokens / 1_000}K`;
  return formatTokenCount(tokens);
}

/** The two figures a summary carries. */
export type CostFigure = 'real' | 'api-equivalent';

/** The figure the Show real cost choice selects. */
export function selectedFigure(showRealCost: boolean): CostFigure {
  return showRealCost ? 'real' : 'api-equivalent';
}

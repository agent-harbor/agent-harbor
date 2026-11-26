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

/**
 * What the real figure is (WUI-AREQ1): subscription-equivalent dollars, the
 * name's tooltip wherever a real figure is shown.
 */
export const REAL_COST_TOOLTIP =
  "Subscription-equivalent: a subscription request costs its share of the plan's price for the quota it used; an API-key request costs what it was charged at API rates.";

/**
 * What an API-equivalent figure is (WUI-AREQ1): the tooltip of every figure,
 * row or heading labelled `API-equivalent`.
 */
export const API_EQUIVALENT_TOOLTIP =
  "API-rate equivalent: what the same tokens would cost at the provider's API list prices. Not what a subscription pays.";

/** The label a section or figure in the API-equivalent figure carries. */
export const API_EQUIVALENT_LABEL = 'API-equivalent';

/**
 * The suffix of a compact figure in the API-rate equivalent (a chip with Show
 * real cost off): `$0.61 API`, so no API-rate figure is ever unlabelled
 * (WUI-AREQ1).
 */
export const API_EQUIVALENT_SUFFIX = ' API';

/** A compact figure's text and tooltip for `figure`: the API-rate one labelled. */
export function labelledFigure(
  text: string,
  figure: CostFigure,
): { text: string; title: string | undefined } {
  return figure === 'api-equivalent'
    ? { text: `${text}${API_EQUIVALENT_SUFFIX}`, title: API_EQUIVALENT_TOOLTIP }
    : { text, title: undefined };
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

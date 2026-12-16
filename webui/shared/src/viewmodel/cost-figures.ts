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

import { format, t } from '../l10n';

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
 * name's tooltip wherever a real figure is shown. The English source text:
 * display code calls {@link realCostTooltip}, which formats it in the current
 * locale; the constant stays for tests that compare against English.
 */
export const REAL_COST_TOOLTIP =
  "Subscription-equivalent: a subscription request costs its share of the plan's price for the quota it used; an API-key request costs what it was charged at API rates.";

/** {@link REAL_COST_TOOLTIP} in the current locale. */
export function realCostTooltip(): string {
  return format(
    t`Subscription-equivalent: a subscription request costs its share of the plan's price for the quota it used; an API-key request costs what it was charged at API rates.`,
  );
}

/**
 * What an API-equivalent figure is (WUI-AREQ1): the tooltip of every figure,
 * row or heading labelled `API-equivalent`. The English source text: display
 * code calls {@link apiEquivalentTooltip}.
 */
export const API_EQUIVALENT_TOOLTIP =
  "API-rate equivalent: what the same tokens would cost at the provider's API list prices. Not what a subscription pays.";

/** {@link API_EQUIVALENT_TOOLTIP} in the current locale. */
export function apiEquivalentTooltip(): string {
  return format(
    t`API-rate equivalent: what the same tokens would cost at the provider's API list prices. Not what a subscription pays.`,
  );
}

/**
 * The label a section or figure in the API-equivalent figure carries. The
 * English source text: display code calls {@link apiEquivalentLabel}.
 */
export const API_EQUIVALENT_LABEL = 'API-equivalent';

/** {@link API_EQUIVALENT_LABEL} in the current locale. */
export function apiEquivalentLabel(): string {
  return format(t({ ctx: 'cost figure label' })`API-equivalent`);
}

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
  if (figure !== 'api-equivalent') return { text, title: undefined };
  const amount = text;
  return {
    // One message, not `text + API_EQUIVALENT_SUFFIX`, so a translation can
    // place the mark where its language puts it.
    text: format(
      t({
        comment: 'amount: a compact dollar figure such as $0.61, in the API-rate equivalent',
      })`${amount} API`,
    ),
    title: apiEquivalentTooltip(),
  };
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

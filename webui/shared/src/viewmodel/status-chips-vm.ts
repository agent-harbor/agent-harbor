/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Status-row chips ViewModel (WPAR-AREQ1 and WPAR-AREQ2 of specs/WebUI-PRD.md;
 * SVSB-AREQ3, SVSB-AREQ6 and SVSB-AREQ10 of specs/Session-Viewer-Status-Bar.md):
 * the cost, spending-rate and `N% ctx` chips of the task details page's info row,
 * and the content of the cost popup and of the context popup's usage rows.
 *
 * **What lives here and what does not.** The figures are the server's: every
 * dollar, rate, percentage, window and compaction below is a field of
 * `SessionUsageSummary` (REST-Service/API.md § Session Usage Summary), computed
 * by `ah_llm_cost` from the session's usage records. This module holds no price
 * table, ledger or occupancy rule and parses no usage record. What it does word
 * itself is presentation of a figure it is handed: micro-dollars as `$12.34`
 * (the status row's format), token counts with thousands separators, the `~`
 * mark where the summary says the real figure is approximate, and the labels of
 * the popup rows, as the TUI words them
 * (`crates/ah-tui/src/view_model/cost_popup.rs`).
 *
 * **Data flow.** One `SessionUsageSummary` per session arrives on the
 * level=detail watch stream: the snapshot at once on every connect, then a change on
 * each change. Each frame replaces the whole state (nothing is a delta, so a
 * reconnect needs no reconciliation) and the ViewModel never asks for the summary
 * again: there is no timer here, and so no polling.
 *
 * **Architecture Pattern**: framework-free; the services (the preference read and
 * write, the stream) are injected, so the class runs under plain unit tests. A
 * view subscribes and renders `state`.
 */

import type {
  SessionUsageContext,
  SessionUsageCostRow,
  SessionUsageSummary,
} from '@agent-harbor/rest-client';
import { modelLabel, modelTooltip } from '../lib/model-display-name.js';

import {
  APPROXIMATE_MARK,
  formatMicroUsd,
  formatTokenCount,
  formatWindow,
  selectedFigure,
  type CostFigure,
} from './cost-figures';
import type { UsageSummaryHandlers } from './watch-stream-vm';

export type { UsageSummaryHandlers };

// =============================================================================
// Chips
// =============================================================================

/** The ids of the chips, in the status row's order (cost, spending rate, then context). */
export type StatusChipId = 'cost' | 'rate' | 'context';

/** A chip of the info row. */
export interface StatusChip {
  id: StatusChipId;
  /** The chip's text (`$0.61`, `~$2.49/h`, `3% ctx`). */
  text: string;
  /** The accessible name: what the chip shows and what a click opens. */
  ariaLabel: string;
  /** The context chip's part used, 0 to 1 (its pie). */
  fraction?: number;
}

export { APPROXIMATE_MARK, formatMicroUsd, formatTokenCount, formatWindow, selectedFigure };
export type { CostFigure };

/**
 * Whether the figure carries the `~` mark: the real figure when the summary says
 * it is approximate (SVSB § Segments, Cost). The API-equivalent figure never is.
 */
function isApproximate(summary: SessionUsageSummary, figure: CostFigure): boolean {
  return figure === 'real' && summary.cost.realApproximate;
}

function mark(summary: SessionUsageSummary, figure: CostFigure): string {
  return isApproximate(summary, figure) ? APPROXIMATE_MARK : '';
}

function totalMicroUsd(summary: SessionUsageSummary, figure: CostFigure): number {
  return figure === 'real' ? summary.cost.realMicroUsd : summary.cost.apiEquivalentMicroUsd;
}

function rateMicroUsdPerHour(summary: SessionUsageSummary, figure: CostFigure): number {
  return figure === 'real'
    ? summary.rate.realMicroUsdPerHour
    : summary.rate.apiEquivalentMicroUsdPerHour;
}

function rowMicroUsd(row: SessionUsageCostRow, figure: CostFigure): number {
  return figure === 'real' ? row.realMicroUsd : row.apiEquivalentMicroUsd;
}

/** `$12.34` or `~$12.34`: the session's total in `figure`. */
export function costText(summary: SessionUsageSummary, figure: CostFigure): string {
  return `${mark(summary, figure)}${formatMicroUsd(totalMicroUsd(summary, figure))}`;
}

/** `$4.20/h` or `~$4.20/h`: the spending rate in `figure`. */
export function rateText(summary: SessionUsageSummary, figure: CostFigure): string {
  return `${mark(summary, figure)}${formatMicroUsd(rateMicroUsdPerHour(summary, figure))}/h`;
}

/**
 * The chips a summary shows: none without a usage source (SVSB § Segments,
 * "Shown when"), else the cost, the spending rate and `N% ctx`. `N` is the
 * summary's `context.percent`; before the first measurable main request the
 * summary has no `context` and the chip reads `0% ctx` (REST-Service/API.md,
 * `usageSource`).
 */
export function statusChips(
  summary: SessionUsageSummary | null,
  showRealCost: boolean,
): StatusChip[] {
  if (!summary || !summary.usageSource) return [];
  const figure = selectedFigure(showRealCost);
  const cost = costText(summary, figure);
  const rate = rateText(summary, figure);
  const percent = summary.context?.percent ?? 0;
  return [
    { id: 'cost', text: cost, ariaLabel: `Session cost ${cost}, open the cost breakdown` },
    {
      id: 'rate',
      text: rate,
      ariaLabel: `Spending rate ${rate}, open the cost breakdown`,
    },
    {
      id: 'context',
      text: `${percent}% ctx`,
      ariaLabel: `Context ${percent}% used, open the context usage`,
      fraction: Math.min(1, Math.max(0, percent / 100)),
    },
  ];
}

// =============================================================================
// The cost popup (SVSB-AREQ6, SVSB-AREQ10, § Cost popup)
// =============================================================================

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

/** A figure of the popup with the lines that state its basis. */
export interface CostPopupFigure {
  figure: CostFigure;
  /** `Real cost` or `API-equivalent cost`. */
  name: string;
  /** What the figure is: {@link REAL_COST_TOOLTIP} or {@link API_EQUIVALENT_TOOLTIP}. */
  title: string;
  /** `$12.34` or `~$12.34`. */
  text: string;
  /** What the figure rests on, one line each. */
  basis: string[];
}

/** A labelled value row (`Main conversation`, `$1.20`). */
export interface PopupRow {
  label: string;
  value: string;
  /** The label's tooltip (the full model id behind a model's name). */
  title?: string;
}

/** A group of rows under a heading. */
export interface PopupSection {
  heading: string;
  /** The heading's tooltip: {@link API_EQUIVALENT_TOOLTIP} for a section in that figure. */
  title?: string;
  rows: PopupRow[];
  /** Said in place of rows when the group is empty. */
  emptyNote?: string;
}

/** The spending rate in both figures. */
export interface CostPopupRate {
  /** `Spending rate (last 5 min)`. */
  heading: string;
  rows: PopupRow[];
  /** The rate of each 1-minute bucket in the shown figure, micro-dollars per hour, oldest first. */
  history: number[];
}

/** The cost popup's content for one summary and one choice of figure. */
export interface CostPopup {
  /** The **Show real cost** checkbox. */
  showRealCost: boolean;
  /** The two figures, the shown one first. */
  figures: CostPopupFigure[];
  /** The lineage total, when the conversation continues earlier sessions. */
  lineage: PopupRow | null;
  /** A note under the lineage (`partial: ...`). */
  lineageNote: string | null;
  /**
   * What the session's subscriptions saved against API rates (WUI-AREQ1 item 3):
   * the API-equivalent figure minus the real one, `Saved vs API rates`, or
   * `Cost more than API rates` when it is negative; `null` when the two are equal
   * (every request on an API key, or no request yet).
   */
  savings: PopupRow | null;
  rate: CostPopupRate;
  /** By model, role, token kind (API-equivalent) and account, in the shown figure. */
  breakdowns: PopupSection[];
  /** Unpriced, partial and estimated figures. */
  notes: string[];
}

/** The heading of the cost popup's per-model breakdown. */
export const BY_MODEL_HEADING = 'By model';

/**
 * The cost popup without its own per-model breakdown, for a page that shows
 * one per-model table of its own (the main session and the sub-agents,
 * TDP-AREQ24), so the popup never has two per-model sections that disagree.
 */
export function withoutByModel(popup: CostPopup): CostPopup {
  return {
    ...popup,
    breakdowns: popup.breakdowns.filter(
      section =>
        section.heading !== inFigure(BY_MODEL_HEADING, 'real') &&
        section.heading !== inFigure(BY_MODEL_HEADING, 'api-equivalent'),
    ),
  };
}

function figureName(figure: CostFigure): string {
  return figure === 'real' ? 'Real cost' : `${API_EQUIVALENT_LABEL} cost`;
}

function figureTitle(figure: CostFigure): string {
  return figure === 'real' ? REAL_COST_TOOLTIP : API_EQUIVALENT_TOOLTIP;
}

/**
 * A breakdown's heading in `figure`: as is in the real figure, labelled
 * `(API-equivalent)` in the other, so an API-rate figure is never unlabelled.
 */
function inFigure(heading: string, figure: CostFigure): string {
  return figure === 'real' ? heading : `${heading} (${API_EQUIVALENT_LABEL})`;
}

/** How a role is named in the breakdown (§ Cost popup: main conversation, subagents, compaction, auxiliary calls). */
function roleLabel(role: string): string {
  switch (role) {
    case 'main':
      return 'Main conversation';
    case 'subagent':
      return 'Subagents';
    case 'compaction':
      return 'Compaction';
    default:
      return 'Auxiliary calls';
  }
}

function requestsText(count: number): string {
  return `${count} request${count === 1 ? '' : 's'}`;
}

/** The basis lines of a figure (§ Cost popup: "each with its basis"). */
function basisLines(summary: SessionUsageSummary, figure: CostFigure): string[] {
  if (figure === 'api-equivalent') return [`list prices, table ${summary.priceTableVersion}`];
  const basis = summary.cost.byBasis;
  const lines: string[] = [];
  if (basis.apiKey > 0) {
    lines.push(`API key: real = API-equivalent (${requestsText(basis.apiKey)})`);
  }
  if (basis.planWithoutEstimate > 0) {
    lines.push(`subscription: no plan cost yet (${requestsText(basis.planWithoutEstimate)})`);
  }
  if (basis.unknown > 0) lines.push(`account not known (${requestsText(basis.unknown)})`);
  // Every request has one basis; the rest were served on a plan with a plan-cost estimate.
  const planEstimate = summary.requests - basis.apiKey - basis.planWithoutEstimate - basis.unknown;
  if (planEstimate > 0) {
    lines.push(`subscription: share of the plan price (${requestsText(planEstimate)})`);
  }
  if (basis.planWithoutEstimate > 0 || basis.unknown > 0) {
    lines.push(`${APPROXIMATE_MARK}: API-equivalent where no real cost is known`);
  }
  return lines;
}

function groupRows(
  heading: string,
  rows: SessionUsageCostRow[],
  figure: CostFigure,
  summary: SessionUsageSummary,
  label: (key: string) => string = key => key,
  title?: (key: string) => string | undefined,
): PopupSection {
  return {
    heading: inFigure(heading, figure),
    ...(figure === 'api-equivalent' ? { title: API_EQUIVALENT_TOOLTIP } : {}),
    rows: rows.map(row => {
      const tooltip = title?.(row.key);
      return {
        label: label(row.key),
        value: `${mark(summary, figure)}${formatMicroUsd(rowMicroUsd(row, figure))}`,
        ...(tooltip ? { title: tooltip } : {}),
      };
    }),
    emptyNote: 'No requests yet',
  };
}

/**
 * The cost popup of `summary` when the Show real cost choice is `showRealCost`:
 * the shown figure first, the other always (the alternative value), the rate in
 * both, the sparkline's buckets and the breakdowns. The agent's own total is not
 * in the summary (REST-Service/API.md), so it is not shown.
 */
export function costPopup(summary: SessionUsageSummary, showRealCost: boolean): CostPopup {
  const shown = selectedFigure(showRealCost);
  const other: CostFigure = shown === 'real' ? 'api-equivalent' : 'real';
  const figures = [shown, other].map(
    (figure): CostPopupFigure => ({
      figure,
      name: figureName(figure),
      title: figureTitle(figure),
      text: costText(summary, figure),
      basis: basisLines(summary, figure),
    }),
  );

  const lineage = summary.cost.lineage;
  const lineageMicroUsd = lineage
    ? shown === 'real'
      ? lineage.realMicroUsd
      : lineage.apiEquivalentMicroUsd
    : 0;

  const kinds = summary.cost.byKind;
  const kindRows: Array<[string, number, boolean]> = [
    ['Uncached input', kinds.uncachedInput, true],
    ['Cache reads', kinds.cacheRead, true],
    ['5-minute cache writes', kinds.cacheWrite5m, true],
    ['1-hour cache writes', kinds.cacheWrite1h, true],
    ['Cache writes', kinds.cacheWriteDefault, false],
    ['Output', kinds.output, true],
    ['Web searches', kinds.webSearch, false],
    ['Reported by the provider', summary.cost.providerReportedMicroUsd, false],
  ];

  const history =
    shown === 'real'
      ? summary.rate.history.realMicroUsdPerHour
      : summary.rate.history.apiEquivalentMicroUsdPerHour;

  const notes: string[] = [];
  if (summary.unpricedRequests > 0) {
    notes.push(
      `${requestsText(summary.unpricedRequests)} not priced (model not in the price table)`,
    );
  }
  if (summary.partial) notes.push('Partial: some requests may be missing');
  if (summary.estimated) notes.push('Estimated: a response stream was cut');

  // The saving is the real figure's: a `~` real figure makes it approximate too.
  const savedMicroUsd = summary.cost.apiEquivalentMicroUsd - summary.cost.realMicroUsd;
  const savings: PopupRow | null =
    formatMicroUsd(Math.abs(savedMicroUsd)) === formatMicroUsd(0)
      ? null
      : {
          label: savedMicroUsd > 0 ? 'Saved vs API rates' : 'Cost more than API rates',
          value: `${mark(summary, 'real')}${formatMicroUsd(Math.abs(savedMicroUsd))}`,
          title:
            'The API-equivalent cost minus the real cost: what the subscriptions saved against API rates.',
        };

  return {
    showRealCost,
    figures,
    savings,
    lineage: lineage
      ? {
          label: `Lineage (${lineage.sessions} earlier session${lineage.sessions === 1 ? '' : 's'})`,
          value: `${mark(summary, shown)}${formatMicroUsd(lineageMicroUsd)}`,
        }
      : null,
    lineageNote: lineage?.partial ? 'partial: an earlier session’s cost could not be read' : null,
    rate: {
      heading: `Spending rate (last ${summary.rate.windowMinutes} min)`,
      rows: [shown, other].map(figure => ({
        label: figureName(figure),
        value: rateText(summary, figure),
        title: figureTitle(figure),
      })),
      history: [...history],
    },
    breakdowns: [
      // A model by its name, the full id in the tooltip (assets/model-names.json).
      groupRows(BY_MODEL_HEADING, summary.cost.byModel, shown, summary, modelLabel, modelTooltip),
      groupRows('By role', summary.cost.byRole, shown, summary, roleLabel),
      {
        heading: inFigure('By token kind', 'api-equivalent'),
        title: API_EQUIVALENT_TOOLTIP,
        // The provider's single-lifetime writes, the searches and the provider's
        // own dollars appear only when there are any.
        rows: kindRows
          .filter(([, microUsd, always]) => always || microUsd > 0)
          .map(([label, microUsd]) => ({ label, value: formatMicroUsd(microUsd) })),
      },
      groupRows('By account', summary.cost.byAccount, shown, summary),
    ],
    notes,
  };
}

// =============================================================================
// The context popup's usage rows (SVSB-AREQ3, § Context breakdown)
// =============================================================================

/** The context popup's usage rows, the part drawn from the summary at once. */
export interface ContextUsagePopup {
  /** `3% of 1M (33,400 tokens)`, or `null` before a main request completed. */
  occupancy: string | null;
  /** The model's name (`modelLabel`); its full id is `modelId`, the tooltip. */
  model: string | null;
  modelId: string | null;
  /** Cached, written, uncached and output tokens of the last main request. */
  tokens: PopupRow[];
  /** `#1  1% → 3%`: the compactions in the order they completed. */
  compactions: PopupRow[];
  /** Partial and estimated notes. */
  notes: string[];
}

/** The window the occupancy is against: `1M`, with `(model unknown)` for the default window. */
function windowText(context: SessionUsageContext): string {
  const text = formatWindow(context.window.tokens);
  return context.window.source === 'default' ? `${text} (model unknown)` : text;
}

function percentOrUnknown(percent: number | undefined): string {
  return percent === undefined ? '?' : `${percent}%`;
}

/** The usage rows of the context popup for `summary` (the files and parts are the breakdown's, M12b). */
export function contextUsagePopup(summary: SessionUsageSummary): ContextUsagePopup {
  const context = summary.context;
  const notes: string[] = [];
  if (summary.partial) notes.push('Partial: some requests may be missing');
  if (summary.estimated) notes.push('Estimated: a response stream was cut');
  const compactions = (context?.compactions ?? []).map((compaction, index) => ({
    label: `#${index + 1}`,
    value: `${percentOrUnknown(compaction.beforePercent)} → ${percentOrUnknown(compaction.afterPercent)}`,
  }));
  if (!context) {
    return { occupancy: null, model: null, modelId: null, tokens: [], compactions, notes };
  }
  const written =
    context.cacheWrite5mTokens + context.cacheWrite1hTokens + context.cacheWriteDefaultTokens;
  return {
    occupancy: `${context.percent}% of ${windowText(context)} (${formatTokenCount(context.tokens)} tokens)`,
    model: context.model ? modelLabel(context.model) : context.model,
    modelId: context.model,
    // Each part's count and its share of the occupied tokens, as the TUI shows them.
    tokens: [
      {
        label: 'Cached',
        value: `${formatTokenCount(context.cacheReadTokens)} (${context.cacheReadPercent}%)`,
      },
      {
        label: 'Written',
        value: `${formatTokenCount(written)} (${context.cacheWritePercent}%)`,
      },
      {
        label: 'Uncached',
        value: `${formatTokenCount(context.uncachedInputTokens)} (${context.uncachedInputPercent}%)`,
      },
      {
        label: 'Output',
        value: `${formatTokenCount(context.outputTokens)} (${context.outputPercent}%)`,
      },
    ],
    compactions,
    notes,
  };
}

// =============================================================================
// The ViewModel: state, the stream and the preference
// =============================================================================

/** Where the stream is. */
export type UsageStreamStatus =
  /** Nothing opened yet. */
  | 'idle'
  /** Opened; no frame yet. */
  | 'connecting'
  /** A frame arrived. */
  | 'live'
  /** The connection broke and the browser is reconnecting; the last summary stays. */
  | 'reconnecting'
  /** The browser gave up (`401`, `404`); the last summary, if any, stays. */
  | 'closed';

/** The services the ViewModel needs; the page's services supply the live ones. */
export interface StatusChipsServices {
  /** The `show_real_cost` field of the user preferences; `undefined` when unset. */
  readShowRealCost(): Promise<boolean | undefined>;
  /** Writes `show_real_cost` through `PUT /api/v1/user/preferences`. */
  writeShowRealCost(value: boolean): Promise<void>;
  /** Opens the session's `level=detail` watch stream; the returned function closes it. */
  openStream(sessionId: string, handlers: UsageSummaryHandlers): () => void;
}

/** What a view renders. */
export interface StatusChipsState {
  /** The latest frame, whole; `null` before the first. */
  summary: SessionUsageSummary | null;
  /** The Show real cost choice (default on, the TUI's default). */
  showRealCost: boolean;
  status: UsageStreamStatus;
  /** Words for a refused write of the preference, until the next successful one. */
  preferenceError: string | null;
}

/** Whether the preference, when unset, reads as on (SVSB-AREQ6). */
export const SHOW_REAL_COST_DEFAULT = true;

/** See the module comment. */
export class StatusChipsVM {
  private current: StatusChipsState = {
    summary: null,
    showRealCost: SHOW_REAL_COST_DEFAULT,
    status: 'idle',
    preferenceError: null,
  };
  private readonly listeners = new Set<() => void>();
  private closeStream: (() => void) | null = null;
  /** Bumps on every connect and dispose, so a late answer for an earlier session is dropped. */
  private generation = 0;
  /** The writes of the checkbox, in order, so the last click is the stored choice. */
  private writes: Promise<void> = Promise.resolve();
  /** Whether the viewer clicked the checkbox, which makes the stored choice stale. */
  private choiceMade = false;

  constructor(private readonly services: StatusChipsServices) {}

  get state(): StatusChipsState {
    return this.current;
  }

  /** The chips of the current state, in the status row's order. */
  get chips(): StatusChip[] {
    return statusChips(this.current.summary, this.current.showRealCost);
  }

  /** The cost popup of the current state, or `null` without a usage source. */
  get costPopup(): CostPopup | null {
    const { summary, showRealCost } = this.current;
    return summary?.usageSource ? costPopup(summary, showRealCost) : null;
  }

  /** The context popup's usage rows, or `null` without a usage source. */
  get contextPopup(): ContextUsagePopup | null {
    const { summary } = this.current;
    return summary?.usageSource ? contextUsagePopup(summary) : null;
  }

  /** Calls `listener` after every change of the state; returns the unsubscribe. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /**
   * Opens the stream of `sessionId` (closing the one of an earlier session and
   * forgetting its summary) and reads the preference once. The first frame of
   * the stream is the initial state; nothing is asked of the server afterwards.
   */
  connect(sessionId: string): void {
    this.closeCurrentStream();
    const generation = ++this.generation;
    this.update({ summary: null, status: 'connecting' });
    void this.readPreference(generation);
    try {
      this.closeStream = this.services.openStream(sessionId, {
        onSnapshot: summary => {
          if (generation !== this.generation) return;
          this.update({ summary, status: 'live' });
        },
        onChange: fields => {
          if (generation !== this.generation) return;
          // A change before any snapshot has no summary to change; the snapshot comes first.
          const base = this.current.summary;
          if (base === null) return;
          this.update({ summary: { ...base, ...fields }, status: 'live' });
        },
        onError: closed => {
          if (generation !== this.generation) return;
          this.update({ status: closed ? 'closed' : 'reconnecting' });
        },
      });
    } catch {
      // No stream could be opened (the browser has no EventSource, or the page runs on the
      // server): there is no usage source to show, and the page is not the worse for it.
      this.closeStream = null;
      this.update({ status: 'closed' });
    }
  }

  /** Closes the stream and forgets the summary (the session is gone or changed). */
  disconnect(): void {
    this.generation += 1;
    this.closeCurrentStream();
    if (this.current.summary !== null || this.current.status !== 'idle') {
      this.update({ summary: null, status: 'idle' });
    }
  }

  /** Closes the stream for good and drops the subscribers. */
  dispose(): void {
    this.disconnect();
    this.listeners.clear();
  }

  /**
   * The Show real cost checkbox: both chips switch at once and the choice is
   * written to `show_real_cost`. A refused write puts the old choice back and
   * says so in `preferenceError`.
   */
  setShowRealCost(value: boolean): Promise<void> {
    const previous = this.current.showRealCost;
    if (value === previous && this.current.preferenceError === null) return this.writes;
    this.choiceMade = true;
    this.update({ showRealCost: value, preferenceError: null });
    const generation = this.generation;
    this.writes = this.writes.then(async () => {
      try {
        await this.services.writeShowRealCost(value);
      } catch (error) {
        if (generation !== this.generation) return;
        this.update({
          showRealCost: previous,
          preferenceError: `Could not save Show real cost: ${errorText(error)}`,
        });
      }
    });
    return this.writes;
  }

  /** Toggles the checkbox. */
  toggleShowRealCost(): Promise<void> {
    return this.setShowRealCost(!this.current.showRealCost);
  }

  private async readPreference(generation: number): Promise<void> {
    try {
      const stored = await this.services.readShowRealCost();
      if (generation !== this.generation) return;
      // A click that came first is the newer choice.
      if (this.choiceMade) return;
      this.update({ showRealCost: stored ?? SHOW_REAL_COST_DEFAULT });
    } catch {
      // The preference is a convenience: the default stands.
    }
  }

  private closeCurrentStream(): void {
    const close = this.closeStream;
    this.closeStream = null;
    close?.();
  }

  private update(patch: Partial<StatusChipsState>): void {
    this.current = { ...this.current, ...patch };
    for (const listener of [...this.listeners]) listener();
  }
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

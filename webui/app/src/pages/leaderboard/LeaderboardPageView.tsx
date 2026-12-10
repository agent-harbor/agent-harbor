/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Leaderboard page View: ranked model performance per arena category
 * (Coding, Chat, Research, Deep Thinking) with ELO, battles, win rate and
 * trend, filtered by language, task type and time range, and sortable by
 * any column. A read is loading (skeleton rows), failed (an error banner with
 * Retry over an earlier read's rows, marked stale), empty ("No battles yet")
 * or ready (ARENA-20..29). A pure View: the route owns the state; the story
 * renders this same View (ARENA §8: no story-only copy).
 */

import { For, Match, Show, Switch, onCleanup, type JSX } from 'solid-js';
import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import { SignInMessage } from '@agent-harbor/webui-shared/components/sign-in/SignInParts';
import { getCategoryLabel } from '@agent-harbor/webui-shared/viewmodel/arena-vm';
import {
  CODING_LANGUAGES,
  CODING_TASK_TYPES,
  type CodingTaskType,
  formatElo,
  formatTrend,
  formatWinRate,
  getTrendColor,
  LEADERBOARD_CATEGORIES,
} from '@agent-harbor/webui-shared/viewmodel/leaderboard-vm';

export type LeaderboardTimeRange = '7d' | '30d' | 'all';

/** A sortable column of the table (ARENA-22). */
export type LeaderboardSortColumn =
  | 'rank'
  | 'model'
  | 'provider'
  | 'elo'
  | 'battles'
  | 'winRate'
  | 'trend';

/** The table's sort: a column and its direction. */
export interface LeaderboardSort {
  column: LeaderboardSortColumn;
  direction: 'ascending' | 'descending';
}

/**
 * The state of the chosen filter's read (ARENA-28, ARENA-29): `loading`
 * before its first answer, `error` when the newest read failed, `empty` when
 * it succeeded with no ratings, `ready` otherwise.
 */
export type LeaderboardStatus = 'loading' | 'error' | 'empty' | 'ready';

export interface LeaderboardPageViewProps {
  category: ArenaCategory;
  language: string;
  /** The coding task type; `all` outside the coding category (ARENA-21). */
  taskType: CodingTaskType;
  timeRange: LeaderboardTimeRange;
  status: LeaderboardStatus;
  /** Why the newest read failed, while `status` is `error`. */
  error: string | undefined;
  /** The rows are an earlier read's, shown under the error banner. */
  stale: boolean;
  /** A retry of the failed read is running; the banner stays until it answers. */
  retrying: boolean;
  /** The rows in the table's sort order. */
  ratings: ModelRating[];
  /** A row's rank: its place in ELO order, whatever the sort. */
  rankOf: (rating: ModelRating) => number;
  sort: LeaderboardSort;
  totalBattles: number;
  lastUpdated: string;
  onCategoryChange: (category: ArenaCategory) => void;
  onLanguageChange: (language: string) => void;
  onTaskTypeChange: (taskType: CodingTaskType) => void;
  onTimeRangeChange: (range: LeaderboardTimeRange) => void;
  /** Sort by a column; the sorted column again reverses the direction. */
  onSort: (column: LeaderboardSortColumn) => void;
  /** Read the chosen filter again after a failed read. */
  onRetry: () => void;
}

/** The table's columns, in order: header, sort column, alignment. */
const COLUMNS: {
  label: string;
  column: LeaderboardSortColumn;
  align: 'center' | 'left' | 'right';
}[] = [
  { label: 'Rank', column: 'rank', align: 'center' },
  { label: 'Model', column: 'model', align: 'left' },
  { label: 'Provider', column: 'provider', align: 'left' },
  { label: 'ELO', column: 'elo', align: 'right' },
  { label: 'Battles', column: 'battles', align: 'right' },
  { label: 'Win rate', column: 'winRate', align: 'right' },
  { label: 'Trend', column: 'trend', align: 'right' },
];

/** Header cell classes per alignment, as static strings. */
const HEADER_CLASS: Record<'center' | 'left' | 'right', string> = {
  center: 'w-16 px-3 py-3 text-center',
  left: 'px-3 py-3',
  right: 'px-3 py-3 text-right',
};

/** Skeleton rows while a filter's first read runs (ARENA-29). */
const SKELETON_ROWS = 6;

/** Trend tones as static classes (a class built at runtime is never generated). */
const TREND_CLASS: Record<string, string> = {
  'status-success': 'text-status-success-text',
  'status-error': 'text-status-error-text',
  muted: 'text-secondary',
};

function languageLabel(lang: string): string {
  if (lang === 'all') return 'All languages';
  if (lang === 'c-cpp') return 'C/C++';
  return lang.charAt(0).toUpperCase() + lang.slice(1);
}

/** The rank as a digit; the podium (1-3) in a tinted 20 px circle (a fill, no ring), no emoji (ARENA-23). */
function Rank(props: { rank: number }): JSX.Element {
  return (
    <span
      aria-label={`Rank ${props.rank}`}
      class={`inline-flex h-5 min-w-5 items-center justify-center rounded-full px-1 text-xs tabular-nums ${
        props.rank <= 3 ? 'bg-brand/15 font-semibold text-heading' : 'font-medium text-secondary'
      }`}
    >
      {props.rank}
    </span>
  );
}

/** A column header's button: the label and, on the sorted column, its direction's arrow. */
function SortButton(props: {
  label: string;
  direction: LeaderboardSort['direction'] | undefined;
  onClick: () => void;
}): JSX.Element {
  return (
    <button
      type="button"
      onClick={() => props.onClick()}
      class="inline-flex items-center gap-1 uppercase tracking-wider hover:text-primary focus-visible:text-primary"
      classList={{ 'text-primary': props.direction !== undefined }}
    >
      {props.label}
      {/* The arrow is decorative: aria-sort on the cell names the direction. */}
      <span aria-hidden="true" class="w-2 text-center">
        {props.direction === 'ascending' ? '▲' : props.direction === 'descending' ? '▼' : ''}
      </span>
    </button>
  );
}

/** One model's row; its rank is its place in ELO order, whatever the sort (ARENA-22). */
function RatingRow(props: LeaderboardPageViewProps & { rating: ModelRating }): JSX.Element {
  return (
    <tr
      class="border-b border-bdr transition-colors last:border-0 hover:bg-surface-hover"
      data-model-id={props.rating.modelId}
    >
      <td class="px-3 py-2.5 text-center">
        <Rank rank={props.rankOf(props.rating)} />
      </td>
      <td class="px-3 py-2.5 font-medium text-primary">{props.rating.modelName}</td>
      <td class="px-3 py-2.5 text-secondary">{props.rating.provider}</td>
      <td class="px-3 py-2.5 text-right font-mono font-semibold text-primary">
        {formatElo(props.rating.elo)}
      </td>
      <td class="px-3 py-2.5 text-right tabular-nums text-secondary">{props.rating.battles}</td>
      <td class="px-3 py-2.5 text-right tabular-nums text-secondary">
        {formatWinRate(props.rating.wins, props.rating.battles)}
      </td>
      <td
        class={`px-3 py-2.5 text-right text-xs font-semibold tabular-nums ${
          TREND_CLASS[getTrendColor(props.rating.trend)] ?? 'text-secondary'
        }`}
      >
        {formatTrend(props.rating.trend)}
      </td>
    </tr>
  );
}

/** Placeholder rows at the table's row height while the first read runs. */
function SkeletonRows(): JSX.Element {
  return (
    <For each={Array.from({ length: SKELETON_ROWS })}>
      {() => (
        <tr class="border-b border-bdr last:border-0" aria-hidden="true" data-skeleton="">
          <For each={COLUMNS}>
            {() => (
              <td class="px-3 py-3">
                <span class="block h-4 w-full animate-pulse rounded bg-surface-skeleton" />
              </td>
            )}
          </For>
        </tr>
      )}
    </For>
  );
}

export function LeaderboardPageView(props: LeaderboardPageViewProps): JSX.Element {
  // The page heading takes the focus when the error banner leaves while its
  // Retry button holds it, so a keyboard operator is not dropped to <body>.
  let heading: HTMLHeadingElement | undefined;
  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page">
      {/* Header with category tabs */}
      <div class="border-b border-bdr px-gutter-page">
        <h2
          ref={heading}
          tabIndex={-1}
          class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary"
        >
          Leaderboard
        </h2>
        <nav class="flex gap-1" aria-label="Leaderboard category tabs" role="tablist">
          <For each={LEADERBOARD_CATEGORIES}>
            {cat => (
              <button
                onClick={() => props.onCategoryChange(cat)}
                class="tab"
                aria-selected={props.category === cat}
                role="tab"
              >
                {getCategoryLabel(cat)}
              </button>
            )}
          </For>
        </nav>
      </div>

      {/* Filters row: no rule under it, the space before the table separates
          them (one boundary per separation, Design-System.md "Borders"). */}
      <div class="flex items-center gap-4 px-gutter-page pt-3">
        <Show when={props.category === 'coding'}>
          <label class="flex items-center gap-2 text-xs font-medium text-secondary">
            Language
            <select
              value={props.language}
              onChange={e => props.onLanguageChange(e.currentTarget.value)}
            >
              <For each={[...CODING_LANGUAGES]}>
                {lang => <option value={lang}>{languageLabel(lang)}</option>}
              </For>
            </select>
          </label>
          <label class="flex items-center gap-2 text-xs font-medium text-secondary">
            Task type
            <select
              value={props.taskType}
              onChange={e => props.onTaskTypeChange(e.currentTarget.value as CodingTaskType)}
            >
              <For each={CODING_TASK_TYPES}>
                {type => <option value={type.id}>{type.label}</option>}
              </For>
            </select>
          </label>
        </Show>
        <label class="flex items-center gap-2 text-xs font-medium text-secondary">
          Period
          <select
            value={props.timeRange}
            onChange={e => props.onTimeRangeChange(e.currentTarget.value as LeaderboardTimeRange)}
          >
            <option value="all">All time</option>
            <option value="30d">Last 30 days</option>
            <option value="7d">Last 7 days</option>
          </select>
        </label>
      </div>

      {/* The table scrolls inside the page; the footer stays below it. */}
      <div class="min-h-0 flex-1 overflow-auto px-gutter-page py-4">
        <Show when={props.status === 'error'}>
          {(() => {
            let retry: HTMLButtonElement | undefined;
            onCleanup(() => {
              if (!retry?.contains(document.activeElement)) return;
              // After the banner's removal; skipped when the whole page left.
              queueMicrotask(() => {
                if (heading?.isConnected) heading.focus();
              });
            });
            return (
              <div class="mb-3 max-w-[1200px]">
                <SignInMessage
                  tone="error"
                  testId="leaderboard-error"
                  title="The leaderboard could not be loaded"
                >
                  <p>
                    {props.stale
                      ? `The rows below are from the last read (${props.lastUpdated || 'time unknown'}). `
                      : ''}
                    The request failed: {props.error}
                  </p>
                  {/* Busy, not disabled, while the retry runs: it keeps the focus. */}
                  <button
                    ref={retry}
                    type="button"
                    class="btn btn-secondary mt-2"
                    aria-disabled={props.retrying ? 'true' : undefined}
                    aria-busy={props.retrying ? 'true' : undefined}
                    onClick={() => props.onRetry()}
                    data-testid="leaderboard-retry"
                  >
                    {props.retrying ? 'Retrying…' : 'Retry'}
                  </button>
                </SignInMessage>
              </div>
            );
          })()}
        </Show>
        <Switch>
          <Match when={props.status === 'empty'}>
            <div class="flex flex-col items-center justify-center gap-1 py-16 text-center">
              <p class="text-base font-semibold text-heading">No battles yet</p>
              <p class="text-sm text-secondary">
                Rankings appear once arena battles have been voted on.
              </p>
              <a href="/arena" class="btn btn-primary mt-3">
                Start a battle
              </a>
            </div>
          </Match>
          <Match when={props.status === 'loading' || props.ratings.length > 0}>
            {/* Left-aligned at the page's 24 px edge, with the title, tabs and filters above. */}
            <table
              class="w-full max-w-[1200px] text-left text-sm"
              aria-busy={props.status === 'loading' ? 'true' : undefined}
              data-stale={props.stale ? '' : undefined}
              data-testid="leaderboard-table"
            >
              {/* Stale rows stay at full contrast; the caption says whose they are. */}
              <Show when={props.stale}>
                <caption
                  class="pb-2 text-left text-xs text-secondary"
                  data-testid="leaderboard-stale"
                >
                  Stale: these rows are from the last read
                  {props.lastUpdated ? `, ${props.lastUpdated}` : ''}.
                </caption>
              </Show>
              <thead class="sticky top-0 bg-surface-page">
                <tr class="border-b border-bdr text-xs font-medium uppercase tracking-wider text-secondary">
                  <For each={COLUMNS}>
                    {column => (
                      <th
                        scope="col"
                        class={HEADER_CLASS[column.align]}
                        aria-sort={
                          props.sort.column === column.column ? props.sort.direction : undefined
                        }
                      >
                        <SortButton
                          label={column.label}
                          direction={
                            props.sort.column === column.column ? props.sort.direction : undefined
                          }
                          onClick={() => props.onSort(column.column)}
                        />
                      </th>
                    )}
                  </For>
                </tr>
              </thead>
              <tbody>
                <Show when={props.status !== 'loading'} fallback={<SkeletonRows />}>
                  <For each={props.ratings}>
                    {rating => <RatingRow {...props} rating={rating} />}
                  </For>
                </Show>
              </tbody>
            </table>
          </Match>
        </Switch>
      </div>

      <Show when={props.ratings.length > 0 && props.status !== 'loading'}>
        {/* Inside the gutter and as wide as the table, so its rule ends where
            the table's rules end. */}
        <div class="mx-gutter-page flex max-w-[1200px] items-center justify-between border-t border-bdr py-3 text-xs text-secondary">
          <span>{props.totalBattles} total battles</span>
          <Show when={props.lastUpdated}>
            <span>Last updated: {props.lastUpdated}</span>
          </Show>
        </div>
      </Show>
    </div>
  );
}

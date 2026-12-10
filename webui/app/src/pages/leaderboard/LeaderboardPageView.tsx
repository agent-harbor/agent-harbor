/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Leaderboard page View: ranked model performance per arena category
 * (Coding, Chat, Research, Deep Thinking) with ELO, battles, win rate and
 * trend, filtered by the category's own filters (coding's language and task
 * type, chat's question complexity, research's research type) and the time
 * range, and sorted by any column (ARENA-20 to ARENA-22). It tells a read that runs (skeleton rows), a
 * read that failed (an error banner with Retry, an earlier read's rows kept
 * and marked stale) and a read that returned nothing (the empty state) apart
 * (ARENA-28, ARENA-29). A pure View: the route owns the state; the story
 * renders this same View (ARENA §8: no story-only copy).
 */

import { For, Match, Show, Switch, type JSX } from 'solid-js';
import type { ArenaCategory } from '@agent-harbor/rest-client';
import { getCategoryLabel } from '@agent-harbor/webui-shared/viewmodel/arena-vm';
import {
  CHAT_QUESTION_COMPLEXITIES,
  CODING_LANGUAGES,
  CODING_TASK_TYPES,
  formatElo,
  formatTrend,
  formatWinRate,
  getQuestionComplexityLabel,
  getResearchTypeLabel,
  getTaskTypeLabel,
  getTrendColor,
  LEADERBOARD_CATEGORIES,
  RESEARCH_TYPES,
  type ChatQuestionComplexity,
  type CodingTaskType,
  type ResearchType,
} from '@agent-harbor/webui-shared/viewmodel/leaderboard-vm';

import type { LeaderboardRow, LeaderboardSort, LeaderboardSortColumn } from './leaderboard-rows';

export type LeaderboardTimeRange = '7d' | '30d' | 'all';

/** The read states the page tells apart (ARENA-28, ARENA-29). */
export type LeaderboardStatus = 'loading' | 'error' | 'empty' | 'ready';

export interface LeaderboardPageViewProps {
  category: ArenaCategory;
  language: string;
  taskType: CodingTaskType;
  questionComplexity: ChatQuestionComplexity;
  researchType: ResearchType;
  timeRange: LeaderboardTimeRange;
  status: LeaderboardStatus;
  /** The rows shown are an earlier read's; the latest read failed. */
  stale: boolean;
  /** Why the latest read failed (`status` is `error`). */
  error: string | undefined;
  /** The ratings in the table's order, each with its rank. */
  rows: LeaderboardRow[];
  sort: LeaderboardSort;
  totalBattles: number;
  lastUpdated: string;
  onCategoryChange: (category: ArenaCategory) => void;
  onLanguageChange: (language: string) => void;
  onTaskTypeChange: (taskType: CodingTaskType) => void;
  onQuestionComplexityChange: (complexity: ChatQuestionComplexity) => void;
  onResearchTypeChange: (researchType: ResearchType) => void;
  onTimeRangeChange: (range: LeaderboardTimeRange) => void;
  onSort: (column: LeaderboardSortColumn) => void;
  onRetry: () => void;
}

/** The table's columns: header, sort key, and whether the cell is a number. */
const COLUMNS: ReadonlyArray<{
  column: LeaderboardSortColumn;
  label: string;
  numeric: boolean;
  class: string;
}> = [
  { column: 'rank', label: 'Rank', numeric: false, class: 'w-20 text-center' },
  { column: 'model', label: 'Model', numeric: false, class: 'text-left' },
  { column: 'provider', label: 'Provider', numeric: false, class: 'text-left' },
  { column: 'elo', label: 'ELO', numeric: true, class: 'text-right' },
  { column: 'battles', label: 'Battles', numeric: true, class: 'text-right' },
  { column: 'winRate', label: 'Win rate', numeric: true, class: 'text-right' },
  { column: 'trend', label: 'Trend', numeric: true, class: 'text-right' },
];

/** Skeleton rows while the first read of a filter runs (SET-7). */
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

/**
 * One labelled filter select. Every filter is the same control with its own
 * option list, so each category's filters read and behave alike (ARENA-21).
 */
function FilterSelect<T extends string>(props: {
  label: string;
  value: T;
  options: readonly T[];
  optionLabel: (option: T) => string;
  onChange: (value: T) => void;
}): JSX.Element {
  return (
    <label class="flex items-center gap-2 text-xs font-medium text-secondary">
      {props.label}
      <select
        value={props.value}
        // The options are exactly `props.options`, so the value is one of them.
        onChange={e => props.onChange(e.currentTarget.value as T)}
      >
        <For each={props.options}>
          {option => <option value={option}>{props.optionLabel(option)}</option>}
        </For>
      </select>
    </label>
  );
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

/** The 12 px sort glyph (SET-30): up for ascending, down for descending. */
function SortGlyph(props: { direction: 'ascending' | 'descending' | undefined }): JSX.Element {
  return (
    <svg
      aria-hidden="true"
      viewBox="0 0 12 12"
      class="size-3 flex-none"
      classList={{ invisible: props.direction === undefined }}
      fill="currentColor"
    >
      <path d={props.direction === 'ascending' ? 'M6 3 10 8.5H2Z' : 'M6 9 2 3.5h8Z'} />
    </svg>
  );
}

/** A sortable column header: the whole cell is the button (ARENA-80, SET-30). */
function SortHeader(props: {
  column: LeaderboardSortColumn;
  label: string;
  numeric: boolean;
  class: string;
  sort: LeaderboardSort;
  onSort: (column: LeaderboardSortColumn) => void;
}): JSX.Element {
  const direction = () => (props.sort.column === props.column ? props.sort.direction : undefined);
  return (
    <th scope="col" aria-sort={direction() ?? 'none'} class={`p-0 ${props.class}`}>
      <button
        type="button"
        class="flex h-9 w-full items-center gap-1 px-3 font-medium uppercase tracking-wider hover:text-primary"
        classList={{
          'justify-end': props.numeric,
          'justify-center': props.column === 'rank',
          'text-primary': direction() !== undefined,
        }}
        onClick={() => props.onSort(props.column)}
      >
        {props.label}
        <SortGlyph direction={direction()} />
      </button>
    </th>
  );
}

/** The error banner (SET-8): what failed, the stale rows' time, and Retry. */
function ErrorBanner(props: {
  error: string | undefined;
  stale: boolean;
  lastUpdated: string;
  onRetry: () => void;
}): JSX.Element {
  return (
    <div
      role="alert"
      data-leaderboard-error
      class="mb-3 flex max-w-[1200px] items-start gap-2 rounded-lg border border-status-error bg-status-error/10 px-3 py-2.5 text-sm text-primary"
    >
      <svg
        aria-hidden="true"
        viewBox="0 0 16 16"
        class="mt-0.5 size-4 flex-none text-status-error"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linejoin="round"
      >
        <path d="M8 1.75 15 14H1Z" />
        <path d="M8 6v3.5M8 11.5v.5" stroke-linecap="round" />
      </svg>
      <p class="min-w-0 flex-1">
        The leaderboard could not be read{props.error ? `: ${props.error}` : ''}.
        <Show when={props.stale}>
          {' '}
          Showing the rankings from the last read
          {props.lastUpdated ? ` (last updated ${props.lastUpdated})` : ''}.
        </Show>
      </p>
      <button type="button" class="btn btn-secondary flex-none" onClick={() => props.onRetry()}>
        Retry
      </button>
    </div>
  );
}

export function LeaderboardPageView(props: LeaderboardPageViewProps): JSX.Element {
  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page">
      {/* Header with category tabs */}
      <div class="border-b border-bdr px-gutter-page">
        <h2 class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary">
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
          <FilterSelect<string>
            label="Language"
            value={props.language}
            options={CODING_LANGUAGES}
            optionLabel={languageLabel}
            onChange={language => props.onLanguageChange(language)}
          />
          <FilterSelect
            label="Task type"
            value={props.taskType}
            options={CODING_TASK_TYPES}
            optionLabel={getTaskTypeLabel}
            onChange={taskType => props.onTaskTypeChange(taskType)}
          />
        </Show>
        <Show when={props.category === 'chat'}>
          <FilterSelect
            label="Question complexity"
            value={props.questionComplexity}
            options={CHAT_QUESTION_COMPLEXITIES}
            optionLabel={getQuestionComplexityLabel}
            onChange={complexity => props.onQuestionComplexityChange(complexity)}
          />
        </Show>
        <Show when={props.category === 'research'}>
          <FilterSelect
            label="Research type"
            value={props.researchType}
            options={RESEARCH_TYPES}
            optionLabel={getResearchTypeLabel}
            onChange={researchType => props.onResearchTypeChange(researchType)}
          />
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
          <ErrorBanner
            error={props.error}
            stale={props.stale}
            lastUpdated={props.lastUpdated}
            onRetry={props.onRetry}
          />
        </Show>
        <Switch>
          {/* Only a read that succeeded with no ratings is empty (ARENA-28). */}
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
          <Match when={props.status === 'loading' || props.rows.length > 0}>
            {/* Left-aligned at the page's 24 px edge, with the title, tabs and filters above. */}
            <table
              class="w-full max-w-[1200px] text-left text-sm"
              aria-busy={props.status === 'loading'}
              data-stale={props.stale ? '' : undefined}
            >
              <thead class="sticky top-0 bg-surface-page">
                <tr class="border-b border-bdr text-xs text-secondary">
                  <For each={COLUMNS}>
                    {col => (
                      <SortHeader
                        column={col.column}
                        label={col.label}
                        numeric={col.numeric}
                        class={col.class}
                        sort={props.sort}
                        onSort={props.onSort}
                      />
                    )}
                  </For>
                </tr>
              </thead>
              <tbody>
                <Show
                  when={props.status !== 'loading'}
                  fallback={
                    <For each={Array.from({ length: SKELETON_ROWS })}>
                      {() => (
                        <tr aria-hidden="true" data-skeleton-row class="h-11 border-b border-bdr">
                          <For each={COLUMNS}>
                            {() => (
                              <td class="px-3">
                                <span class="block h-3 animate-pulse rounded bg-surface-skeleton" />
                              </td>
                            )}
                          </For>
                        </tr>
                      )}
                    </For>
                  }
                >
                  <For each={props.rows}>
                    {row => (
                      <tr class="border-b border-bdr transition-colors last:border-0 hover:bg-surface-hover">
                        <td class="px-3 py-2.5 text-center">
                          <Rank rank={row.rank} />
                        </td>
                        <td class="px-3 py-2.5 font-medium text-primary">{row.rating.modelName}</td>
                        <td class="px-3 py-2.5 text-secondary">{row.rating.provider}</td>
                        <td class="px-3 py-2.5 text-right font-mono font-semibold text-primary">
                          {formatElo(row.rating.elo)}
                        </td>
                        <td class="px-3 py-2.5 text-right tabular-nums text-secondary">
                          {row.rating.battles}
                        </td>
                        <td class="px-3 py-2.5 text-right tabular-nums text-secondary">
                          {formatWinRate(row.rating.wins, row.rating.battles)}
                        </td>
                        <td
                          class={`px-3 py-2.5 text-right text-xs font-semibold tabular-nums ${
                            TREND_CLASS[getTrendColor(row.rating.trend)] ?? 'text-secondary'
                          }`}
                        >
                          {formatTrend(row.rating.trend)}
                        </td>
                      </tr>
                    )}
                  </For>
                </Show>
              </tbody>
            </table>
          </Match>
        </Switch>
      </div>

      <Show when={props.status !== 'loading' && props.rows.length > 0}>
        {/* Inside the gutter and as wide as the table, so its rule ends where
            the table's rules end. Stale rows keep their "Last updated" time. */}
        <div class="mx-gutter-page flex max-w-[1200px] items-center justify-between border-t border-bdr py-3 text-xs text-secondary">
          <span>{props.totalBattles} total battles</span>
          <Show when={props.lastUpdated}>
            <span>
              Last updated: {props.lastUpdated}
              <Show when={props.stale}>
                {' '}
                <span data-stale-marker class="font-semibold text-primary">
                  (stale)
                </span>
              </Show>
            </span>
          </Show>
        </div>
      </Show>
    </div>
  );
}

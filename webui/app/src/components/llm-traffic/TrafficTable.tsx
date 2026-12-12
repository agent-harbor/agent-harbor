/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The LLM view's list (specs/LLM-Traffic-Visualizer.md LTV-AREQ2): one
 * 24 px line per exchange, the columns that fit the container (the lane
 * gutter, `#`, time, model and status always), sortable headers, row tints,
 * badges and related-row marks. Virtualized past 200 rows (LTV-AREQ5) with
 * the feed's row virtualizer.
 */

import { createEffect, createMemo, For, on, Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { createRowVirtualizer } from '@agent-harbor/webui-shared/hooks/createRowVirtualizer';
import { modelLabel, modelTooltip } from '@agent-harbor/webui-shared/lib/model-display-name';

import type { LaneCell } from '~/viewmodel/llm-traffic-vm';
import { ExchangeCacheBar } from './CacheBar';
import { formatClock, stateLabel } from '~/viewmodel/llm-traffic-vm';
import {
  BADGE_LABELS,
  compactNumber,
  formatCost,
  formatSeconds,
  laneGutterWidth,
  relativeTime,
  TRAFFIC_COLUMNS,
  waitMs,
  type TrafficColumn,
  type TrafficRow as TrafficRowModel,
  type TrafficSort,
} from '~/viewmodel/llm-traffic-table';

/**
 * Lane colours, cycled: the theme's categorical `--lane-*` tokens, each
 * >= 3:1 on the section in both themes (VIEW-51, VIEW-52).
 */
export const LANE_COLORS = [1, 2, 3, 4, 5, 6].map(n => `var(--lane-${n})`);
export const laneColor = (lane: number) => LANE_COLORS[lane % LANE_COLORS.length]!;
/**
 * A thread chip in its lane's colour: a tint, and text mixed toward the
 * primary text (as the `.chip`'s tone) so it is AA on the tint in both themes.
 */
export const laneChipStyle = (lane: number): JSX.CSSProperties => ({
  color: `color-mix(in oklab, ${laneColor(lane)} 55%, var(--text-primary))`,
  'background-color': `color-mix(in oklab, ${laneColor(lane)} 14%, transparent)`,
});

export const ROW_HEIGHT = 24;

/** A thread's label in a narrow chip: `sub-agent 1` is `sub 1` (the full label in its title). */
export const shortThread = (label: string | undefined) =>
  (label ?? '?').replace(/^sub-agent\b/, 'sub');
/** Past this many rows the list renders only what is near the viewport. */
export const VIRTUALIZE_FROM = 200;

/** One row's lane gutter: 10 px per lane, git-graph style. */
export function LaneGutter(props: {
  cells: LaneCell[];
  related?: 'results' | 'calls' | undefined;
}): JSX.Element {
  const width = () => laneGutterWidth(props.cells.length);
  return (
    <span class="relative flex h-full flex-none items-center" style={{ width: `${width()}px` }}>
      <svg
        width={width()}
        height={ROW_HEIGHT}
        viewBox={`0 0 ${width()} ${ROW_HEIGHT}`}
        aria-hidden="true"
        data-lanes={props.cells.map(cell => cell.glyph).join(',')}
      >
        <For each={props.cells}>
          {(cell, index) => {
            const x = () => index() * 10 + 6;
            const color = laneColor(cell.lane);
            const mid = ROW_HEIGHT / 2;
            return (
              <>
                <Show when={cell.glyph === 'rail' || cell.glyph === 'dot'}>
                  <line
                    x1={x()}
                    y1="0"
                    x2={x()}
                    y2={ROW_HEIGHT}
                    style={{ stroke: color }}
                    stroke-width="2"
                  />
                </Show>
                <Show when={cell.glyph === 'fork'}>
                  <path
                    d={`M ${x() - 10} ${mid} Q ${x()} ${mid} ${x()} ${ROW_HEIGHT}`}
                    style={{ stroke: color }}
                    stroke-width="2"
                    fill="none"
                  />
                </Show>
                <Show when={cell.glyph === 'join'}>
                  <path
                    d={`M ${x()} 0 Q ${x()} ${mid} ${x() - 10} ${mid}`}
                    style={{ stroke: color }}
                    stroke-width="2"
                    fill="none"
                  />
                </Show>
                <Show when={cell.glyph === 'dot'}>
                  <circle cx={x()} cy={mid} r="3.5" style={{ fill: color }} />
                </Show>
              </>
            );
          }}
        </For>
      </svg>
      <Show when={props.related}>
        {related => (
          <span
            class="absolute -start-0.5 text-[11px] text-brand"
            title={
              related() === 'results'
                ? format(t`Carries the tool results of the selected exchange`)
                : format(t`Made the tool calls the selected exchange answers`)
            }
            data-related={related()}
          >
            {related() === 'results' ? '▸' : '◂'}
          </span>
        )}
      </Show>
    </span>
  );
}

/**
 * The duration cell: a bar on the visible rows' longest duration, the wait
 * before the first byte darker, the streaming part lighter, then the seconds.
 */
export function DurationBar(props: {
  durationMs: number | undefined;
  waitMs: number | undefined;
  maxMs: number;
  running: boolean;
}): JSX.Element {
  const total = () => props.durationMs ?? 0;
  const width = () => (props.maxMs > 0 ? Math.max(2, Math.round((total() / props.maxMs) * 32)) : 0);
  const waitWidth = () =>
    total() > 0 && props.waitMs !== undefined
      ? Math.round((Math.min(props.waitMs, total()) / total()) * width())
      : 0;
  return (
    <span class="flex items-center gap-1" data-testid="duration-bar">
      <span class="relative h-2 w-8 flex-none" aria-hidden="true">
        <span
          class="absolute start-0 top-0 h-2 rounded-sm bg-brand/35"
          style={{ width: `${width()}px` }}
        />
        <span
          class="absolute start-0 top-0 h-2 rounded-s-sm bg-brand/80"
          style={{ width: `${waitWidth()}px` }}
        />
      </span>
      <span class="font-mono tabular-nums">
        {props.running ? '⋯' : formatSeconds(props.durationMs)}
      </span>
    </span>
  );
}

function statusClass(row: TrafficRowModel): string {
  switch (row.summary.state) {
    case 'complete':
      return 'text-secondary';
    case 'partial':
    case 'incomplete':
      return 'text-status-warning-text';
    default:
      return 'text-status-error-text';
  }
}

/** The status cell's glyph: never colour alone for a failed or partial exchange (VIEW-23). */
function statusGlyph(row: TrafficRowModel): string {
  switch (row.summary.state) {
    case 'complete':
      return '';
    case 'partial':
      return '◐';
    case 'incomplete':
      return row.summary.endedAtMs === undefined ? '' : '◐';
    default:
      return '⚠';
  }
}

function rowTint(row: TrafficRowModel, selected: boolean): string {
  // A selected row keeps the selected fill; its status cell still says the state.
  if (selected) return 'bg-brand/15 shadow-[inset_0_0_0_1px_var(--brand-primary)]';
  if (row.summary.state === 'error') return 'bg-status-error/10';
  if (row.summary.state === 'partial' || row.summary.state === 'incomplete')
    return 'bg-status-warning/10';
  return '';
}

/** The status cell's short text: `200`, `529`, `ERR`, `⋯`. */
function statusText(row: TrafficRowModel): string {
  const s = row.summary;
  if (s.status !== undefined) return String(s.status);
  if (s.state === 'incomplete' && s.endedAtMs === undefined) return '⋯';
  if (s.state === 'error') return format(t({ ctx: 'traffic status cell, short' })`ERR`);
  if (s.state === 'partial') return format(t({ ctx: 'traffic status cell, short' })`part`);
  return s.state === 'complete' ? format(t({ ctx: 'traffic status cell, short' })`ok`) : '⋯';
}

/** Whether to show the thread: when it is not main, or changes from the row above. */
function showThread(row: TrafficRowModel, above: TrafficRowModel | undefined): boolean {
  if (row.thread?.kind !== 'main') return true;
  return above?.summary.threadId !== row.summary.threadId;
}

export interface TrafficRowProps {
  row: TrafficRowModel;
  above: TrafficRowModel | undefined;
  cells: LaneCell[];
  columns: TrafficColumn[];
  origin: number | undefined;
  absoluteTime: boolean;
  utc: boolean;
  maxDurationMs: number;
  selected: boolean;
  related: 'results' | 'calls' | undefined;
  onSelect: () => void;
  /** The row's context menu (GUI and TUI at this moment), at the pointer. */
  onContextMenu?: ((at: { x: number; y: number }) => void) | undefined;
}

/**
 * A badge (slow first byte, max_tokens, cache miss, retried): a labelled
 * warning chip (VIEW-23). `compact` (no summary column to hold the label)
 * keeps the glyph, its label in the title and for screen readers.
 */
function TrafficBadgeChip(props: {
  badge: TrafficRowModel['badges'][number];
  compact?: boolean;
}): JSX.Element {
  const spec = () => BADGE_LABELS[props.badge];
  return (
    <span class="chip chip-warning flex-none" title={spec().title} data-badge={props.badge}>
      <span aria-hidden="true">{spec().glyph}</span>
      <span class={props.compact ? 'sr-only' : ''}>{spec().label}</span>
    </span>
  );
}

const cellClass = (id: TrafficColumn) => {
  const spec = TRAFFIC_COLUMNS.find(column => column.id === id)!;
  return `${spec.align === 'right' ? 'justify-end text-end' : ''} flex flex-none items-center overflow-hidden whitespace-nowrap`;
};
const cellStyle = (id: TrafficColumn) => {
  const spec = TRAFFIC_COLUMNS.find(column => column.id === id)!;
  return { width: `${spec.width}px` };
};

export function TrafficRow(props: TrafficRowProps): JSX.Element {
  const s = () => props.row.summary;
  const has = (id: TrafficColumn) => props.columns.includes(id);
  const tools = createMemo(() => {
    const counts = new Map<string, number>();
    for (const call of s().toolCalls ?? []) counts.set(call.name, (counts.get(call.name) ?? 0) + 1);
    return [...counts].map(([name, n]) => (n > 1 ? `${name} ×${n}` : name));
  });
  return (
    <div
      role="row"
      aria-selected={props.selected}
      tabindex={props.selected ? 0 : -1}
      class={`relative flex h-6 cursor-pointer items-center gap-1.5 px-1 text-xs ${rowTint(props.row, props.selected)}`}
      classList={{
        'border-transparent hover:bg-surface-hover': !props.selected,
        'opacity-60': !s().inference || props.row.thread?.kind === 'other',
      }}
      data-exchange-id={s().id}
      data-state={s().state}
      data-testid="llm-traffic-row"
      onClick={() => props.onSelect()}
      onContextMenu={event => {
        if (!props.onContextMenu) return;
        event.preventDefault();
        props.onSelect();
        props.onContextMenu({ x: event.clientX, y: event.clientY });
      }}
    >
      <LaneGutter cells={props.cells} related={props.related} />
      <Show when={has('seq')}>
        <span
          role="cell"
          class={`${cellClass('seq')} font-mono tabular-nums text-muted`}
          style={cellStyle('seq')}
        >
          {s().seq}
        </span>
      </Show>
      <Show when={has('time')}>
        <span
          role="cell"
          class={`${cellClass('time')} font-mono tabular-nums text-muted`}
          style={cellStyle('time')}
          title={formatClock(s().startedAtMs, props.utc)}
        >
          {props.absoluteTime
            ? formatClock(s().startedAtMs, props.utc).slice(0, 8)
            : relativeTime(s().startedAtMs, props.origin)}
        </span>
      </Show>
      <Show when={has('thread')}>
        <span role="cell" class={cellClass('thread')} style={cellStyle('thread')}>
          <Show when={showThread(props.row, props.above)}>
            <span
              class="truncate rounded px-1 text-[11px] font-medium"
              title={props.row.thread?.label}
              style={laneChipStyle(props.row.thread?.lane ?? 0)}
            >
              {shortThread(props.row.thread?.label)}
            </span>
          </Show>
        </span>
      </Show>
      <Show when={has('model')}>
        <span
          role="cell"
          class={`${cellClass('model')} truncate text-secondary`}
          style={cellStyle('model')}
          title={modelTooltip(s().model)}
          data-testid="llm-traffic-row-model"
        >
          <span class="truncate" dir="ltr">
            {modelLabel(s().model) || '–'}
          </span>
        </span>
      </Show>
      <Show when={has('status')}>
        <span
          role="cell"
          class={`${cellClass('status')} font-mono ${statusClass(props.row)}`}
          style={cellStyle('status')}
          title={stateLabel(s())}
        >
          <Show when={statusGlyph(props.row)}>
            {glyph => (
              <span class="me-0.5" aria-hidden="true">
                {glyph()}
              </span>
            )}
          </Show>
          {statusText(props.row)}
        </span>
      </Show>
      <Show when={has('prompt')}>
        <span
          role="cell"
          class={`${cellClass('prompt')} gap-1 font-mono tabular-nums`}
          style={cellStyle('prompt')}
        >
          <span>{compactNumber(props.row.prompt?.total)}</span>
          <ExchangeCacheBar summary={s()} />
        </span>
      </Show>
      <Show when={has('delta')}>
        <span
          role="cell"
          class={`${cellClass('delta')} font-mono tabular-nums text-muted`}
          style={cellStyle('delta')}
          title={format(t`Prompt growth since the previous exchange of the thread (computed)`)}
        >
          {props.row.growth === undefined
            ? props.row.previousId === undefined && props.row.prompt
              ? format(t({ ctx: 'prompt growth of a first exchange' })`new`)
              : ''
            : `${props.row.growth >= 0 ? '+' : '−'}${compactNumber(Math.abs(props.row.growth))}`}
        </span>
      </Show>
      <Show when={has('out')}>
        <span
          role="cell"
          class={`${cellClass('out')} font-mono tabular-nums`}
          style={cellStyle('out')}
        >
          {compactNumber(s().usage?.outputTokens)}
        </span>
      </Show>
      <Show when={has('cost')}>
        <span
          role="cell"
          class={`${cellClass('cost')} font-mono tabular-nums text-muted`}
          style={cellStyle('cost')}
          title={format(t`API-equivalent cost (computed)`)}
        >
          {formatCost(s().costUsd)}
        </span>
      </Show>
      <Show when={has('dur')}>
        <span role="cell" class={cellClass('dur')} style={cellStyle('dur')}>
          <DurationBar
            durationMs={s().durationMs}
            waitMs={waitMs(s())}
            maxMs={props.maxDurationMs}
            running={s().state === 'incomplete' && s().endedAtMs === undefined}
          />
        </span>
      </Show>
      {/* Without the summary column the badges take the rest of the row,
          after the last cell, never over it. */}
      <Show when={!has('summary') && props.row.badges.length > 0}>
        <span role="cell" class="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden">
          <For each={props.row.badges}>{badge => <TrafficBadgeChip badge={badge} compact />}</For>
        </span>
      </Show>
      <Show when={has('summary')}>
        <span
          role="cell"
          class="flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden whitespace-nowrap"
        >
          <For each={props.row.badges}>{badge => <TrafficBadgeChip badge={badge} />}</For>
          <For each={tools().slice(0, 3)}>
            {tool => (
              <span
                class="flex-none rounded bg-surface-hover px-1 font-mono text-[11px] text-secondary"
                dir="ltr"
              >
                {tool}
              </span>
            )}
          </For>
          <Show when={tools().length > 3}>
            <span class="flex-none text-[11px] text-muted">+{tools().length - 3}</span>
          </Show>
          <span class="truncate text-muted" dir="auto">
            {s().preview}
          </span>
        </span>
      </Show>
    </div>
  );
}

export interface TrafficTableProps {
  rows: TrafficRowModel[];
  cells: LaneCell[][];
  columns: TrafficColumn[];
  sort: TrafficSort;
  onSort: (column: TrafficColumn) => void;
  selectedId: string | undefined;
  related: Map<string, 'results' | 'calls'>;
  origin: number | undefined;
  absoluteTime: boolean;
  onToggleTime: () => void;
  utc: boolean;
  onSelect: (id: string) => void;
  /** A row's context menu, at the pointer. */
  onContextMenu?: ((id: string, at: { x: number; y: number }) => void) | undefined;
  /** The scroll container, for the view's follow and its keyboard. */
  ref?: (element: HTMLDivElement) => void;
  /** Called when the viewer scrolls (the view's Follow and "N new"). */
  onScroll?: (atBottom: boolean) => void;
  /** What shows when there are no rows (skeleton, empty, empty after filter). */
  empty?: JSX.Element;
}

export function TrafficTable(props: TrafficTableProps): JSX.Element {
  let scroller: HTMLDivElement | undefined;
  let list: HTMLDivElement | undefined;
  const keys = createMemo(() => props.rows.map(row => row.summary.id));
  const virtual = createRowVirtualizer({
    keys,
    container: () => scroller,
    list: () => list,
    enabled: () => props.rows.length > VIRTUALIZE_FROM,
    estimate: ROW_HEIGHT,
    overscanPx: 240,
  });
  const maxDuration = createMemo(() =>
    Math.max(0, ...props.rows.map(row => row.summary.durationMs ?? 0)),
  );
  const rendered = createMemo(() => {
    const { start, end } = virtual.range();
    const out: number[] = [];
    for (let i = start; i <= end; i++) out.push(i);
    return out;
  });
  // The selection stays in view as it moves (keys, a seek, a live follow),
  // and is brought into view when the list opens on it. It lands mid-list on
  // a whole-row offset, so the top row is never half under the header.
  createEffect(
    on(
      () => [props.selectedId, props.rows.length > 0] as const,
      ([id]) => {
        const index = props.rows.findIndex(row => row.summary.id === id);
        if (index < 0 || !scroller) return;
        const top = virtual.offsetOf(index);
        const bottom = top + ROW_HEIGHT;
        if (top < scroller.scrollTop || bottom > scroller.scrollTop + scroller.clientHeight) {
          const above = Math.floor(scroller.clientHeight / ROW_HEIGHT / 2);
          virtual.scrollToIndex(index, { align: 'start', delta: -above * ROW_HEIGHT });
        }
      },
    ),
  );
  const header = (id: TrafficColumn) => TRAFFIC_COLUMNS.find(column => column.id === id)!;
  const lanes = () => props.cells[0]?.length ?? 1;
  return (
    <div
      class="flex min-h-0 flex-1 flex-col"
      role="grid"
      aria-label={format(t`Exchanges`)}
      aria-rowcount={props.rows.length}
    >
      <div
        role="row"
        class="flex h-6 flex-none items-center gap-1.5 border-b border-bdr-subtle px-1 text-[11px] font-medium uppercase tracking-wide text-secondary"
      >
        <span class="flex-none" style={{ width: `${laneGutterWidth(lanes())}px` }} />
        <For each={props.columns.filter(id => id !== 'lane')}>
          {id => {
            const spec = header(id);
            const sorted = () => props.sort.column === id;
            return (
              <button
                type="button"
                role="columnheader"
                aria-sort={
                  sorted() ? (props.sort.direction === 'asc' ? 'ascending' : 'descending') : 'none'
                }
                class={`${id === 'summary' ? 'min-w-0 flex-1 text-start' : `flex-none ${spec.align === 'right' ? 'text-end' : 'text-start'}`} truncate hover:text-primary`}
                classList={{ 'text-primary': sorted() }}
                style={id === 'summary' ? {} : { width: `${spec.width}px` }}
                title={id === 'time' ? `${spec.title}` : spec.title}
                disabled={!spec.sortable && id !== 'time'}
                data-column={id}
                onClick={event => {
                  if (id === 'time' && event.altKey) props.onToggleTime();
                  else if (spec.sortable) props.onSort(id);
                }}
                onDblClick={() => {
                  if (id === 'time') props.onToggleTime();
                }}
              >
                {spec.label}
                <Show when={sorted() && !(id === 'time' && props.sort.direction === 'asc')}>
                  {props.sort.direction === 'asc' ? ' ▲' : ' ▼'}
                </Show>
              </button>
            );
          }}
        </For>
      </div>
      <div
        ref={el => {
          scroller = el;
          props.ref?.(el);
        }}
        class="min-h-0 flex-1 overflow-y-auto overflow-x-hidden"
        onScroll={() => {
          virtual.update();
          if (scroller)
            props.onScroll?.(
              scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 4,
            );
        }}
      >
        <Show when={props.rows.length > 0} fallback={props.empty}>
          <div ref={list} role="rowgroup">
            <div style={{ height: `${virtual.topPad()}px` }} />
            <For each={rendered()}>
              {index => {
                const row = () => props.rows[index]!;
                return (
                  <div ref={el => virtual.measure(row().summary.id, el)}>
                    <TrafficRow
                      row={row()}
                      above={props.rows[index - 1]}
                      cells={props.cells[index] ?? []}
                      columns={props.columns}
                      origin={props.origin}
                      absoluteTime={props.absoluteTime}
                      utc={props.utc}
                      maxDurationMs={maxDuration()}
                      selected={row().summary.id === props.selectedId}
                      related={props.related.get(row().summary.id)}
                      onSelect={() => props.onSelect(row().summary.id)}
                      onContextMenu={
                        props.onContextMenu
                          ? at => props.onContextMenu!(row().summary.id, at)
                          : undefined
                      }
                    />
                  </div>
                );
              }}
            </For>
            <div style={{ height: `${virtual.bottomPad()}px` }} />
          </div>
        </Show>
      </div>
    </div>
  );
}

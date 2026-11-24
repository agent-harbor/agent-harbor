/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The selected exchange (specs/LLM-Traffic-Visualizer.md LTV-AREQ4): a
 * header line with the facts of the call and its Copy menu, `◀ ▶` within its
 * thread, and the tabs Turn (the default), Conversation, Request, Response,
 * Timing and Diff, keyed 1–6. The header has no GUI or TUI buttons (the
 * operator, 2026-11-21: they duplicate the view switch); this moment in the
 * GUI or the TUI is the row's context menu and the `g` / `T` keys.
 */

import { createMemo, For, Show, Switch, Match, type JSX } from 'solid-js';
import { barIconButtonClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import { modelLabel } from '@agent-harbor/webui-shared/lib/model-display-name';

import type { LlmTrafficExchangeDetail } from '@agent-harbor/rest-client';

import { stateLabel } from '~/viewmodel/llm-traffic-vm';
import {
  cachedShare,
  compactNumber,
  formatCost,
  formatSeconds,
  waitMs,
  type TrafficRow,
} from '~/viewmodel/llm-traffic-table';
import { toolLinks, turnDelta } from '~/viewmodel/llm-traffic-turn';
import { BodyViewer } from './BodyViewer';
import type { CopyKind } from './traffic-copy';
import { ConversationTab, ExchangeName, noBodyReason, TurnTab } from './ChatBlocks';
import { DiffTab } from './DiffTab';
import { TimingTab } from './TimingTab';
import { laneChipStyle, shortThread } from './TrafficTable';
import { MenuItem, PopupMenu } from './TrafficToolbar';

export const DETAIL_TABS = [
  ['turn', 'Turn'],
  ['conversation', 'Conversation'],
  ['request', 'Request'],
  ['response', 'Response'],
  ['timing', 'Timing'],
  ['diff', 'Diff'],
] as const;
export type DetailTab = (typeof DETAIL_TABS)[number][0];

export type { CopyKind } from './traffic-copy';

export interface ExchangeDetailProps {
  detail: LlmTrafficExchangeDetail | undefined;
  /** The previous request of the thread, for the Turn tab (when the server sent no delta). */
  previous: LlmTrafficExchangeDetail | undefined;
  /** The exchange the Diff tab compares with, and whether it is loading. */
  compare: LlmTrafficExchangeDetail | undefined;
  compareLoading: boolean;
  comparePicked: boolean;
  onCompare: (id: string | undefined) => void;
  loading: boolean;
  error: string | undefined;
  onRetry: () => void;
  row: TrafficRow | undefined;
  rows: readonly TrafficRow[];
  tab: DetailTab;
  onTab: (tab: DetailTab) => void;
  utc: boolean;
  onOpenExchange: (id: string) => void;
  onCopy: (kind: CopyKind) => void;
  copyOpen: boolean;
  onCopyOpen: (open: boolean) => void;
  /** `#7 of 23` and the steps, when the detail is maximized (`z`). */
  maximized: boolean;
  onMaximize: () => void;
  position: { index: number; count: number };
  onStep: (by: -1 | 1) => void;
}

/** The changes sidebar's tabs (VIEW-26): an underline, 28 px. */
const TAB_SELECTED = 'border-brand font-medium text-heading';
const TAB_IDLE = 'border-transparent text-secondary hover:text-heading';
/** `◀ ▶` and maximize: the shared 24 px icon button (VIEW-25). */
const STEP_BUTTON = `${barIconButtonClass({ size: 'sm' })} text-[12px] disabled:opacity-40`;
/** A text action of the header (Copy ▾, Show list): the same look, sized by its label. */
const textButton = (on = false) =>
  `${barIconButtonClass({ size: 'none', on })} h-6 gap-1 px-2 text-xs`;

export function ExchangeDetail(props: ExchangeDetailProps): JSX.Element {
  let copyButton: HTMLButtonElement | undefined;
  // A detail that is loading keeps the previous one, dimmed (LTV-AREQ8).
  const detail = createMemo<LlmTrafficExchangeDetail | undefined>(
    previous => props.detail ?? previous,
  );
  const delta = createMemo(() => {
    const d = detail();
    return d ? turnDelta(props.previous, d) : undefined;
  });
  const links = createMemo(() => {
    const d = detail();
    return d ? toolLinks(d, props.row?.nextId, props.row?.previousId) : undefined;
  });
  const retriedAs = createMemo(() => {
    const row = props.row;
    if (!row || (row.summary.state !== 'error' && row.summary.state !== 'incomplete'))
      return undefined;
    const next = props.rows.find(candidate => candidate.summary.id === row.nextId);
    return next?.badges.includes('retried') ? next.summary.id : undefined;
  });
  const s = () => detail()?.summary;
  const nameOf = (id: string) => {
    const seq = props.rows.find(row => row.summary.id === id)?.summary.seq;
    return seq !== undefined ? `#${seq}` : 'another exchange';
  };
  const header = () => {
    const summary = s();
    const row = props.row;
    if (!summary) return [];
    const parts: string[] = [];
    parts.push(modelLabel(summary.model) || '–');
    parts.push(stateLabel(summary));
    const wait = waitMs(summary);
    parts.push(
      `${formatSeconds(summary.durationMs)}${wait !== undefined ? ` (first byte ${wait} ms)` : ''}`,
    );
    if (row?.prompt) {
      const share = Math.round(cachedShare(row.prompt) * 100);
      const growth =
        row.growth !== undefined
          ? ` ${row.growth >= 0 ? '+' : '−'}${compactNumber(Math.abs(row.growth))}`
          : '';
      parts.push(`${compactNumber(row.prompt.total)} prompt (${share}% cached)${growth}`);
    }
    if (summary.usage?.outputTokens !== undefined)
      parts.push(`${compactNumber(summary.usage.outputTokens)} out`);
    if (summary.costUsd !== undefined) parts.push(formatCost(summary.costUsd));
    return parts;
  };
  const sameThread = (by: -1 | 1) => (by < 0 ? props.row?.previousId : props.row?.nextId);
  return (
    <div
      class="flex h-full min-h-0 flex-col"
      data-testid="llm-traffic-detail"
      aria-label="Exchange detail"
    >
      <Show when={props.maximized}>
        <div
          class="flex flex-none items-center gap-2 border-b border-bdr-subtle px-2 py-0.5 text-[11px] text-secondary"
          data-testid="detail-strip"
        >
          <button
            type="button"
            class={STEP_BUTTON}
            aria-label="Previous exchange (k)"
            disabled={props.position.index <= 0}
            onClick={() => props.onStep(-1)}
          >
            ◀
          </button>
          <span class="font-mono">
            #{s()?.seq ?? '–'} of {props.position.count}
          </span>
          <button
            type="button"
            class={STEP_BUTTON}
            aria-label="Next exchange (j)"
            disabled={props.position.index >= props.position.count - 1}
            onClick={() => props.onStep(1)}
          >
            ▶
          </button>
          <span class="flex-1" />
          <button
            type="button"
            class={textButton()}
            onClick={() => props.onMaximize()}
            title="Show the list (z)"
          >
            Show list
          </button>
        </div>
      </Show>
      <Show
        when={detail()}
        fallback={
          <div class="p-3 text-xs text-secondary">
            <Show
              when={props.error}
              fallback={props.loading ? 'Loading the exchange…' : 'Select an exchange.'}
            >
              <DetailError message={props.error!} onRetry={props.onRetry} />
            </Show>
          </div>
        }
      >
        {d => (
          <>
            <div
              class="flex flex-none flex-wrap items-center gap-x-2 gap-y-0.5 border-b border-bdr-subtle px-2 py-1 text-xs"
              data-testid="detail-header"
            >
              <span class="flex items-center gap-0.5">
                <button
                  type="button"
                  class={STEP_BUTTON}
                  disabled={!sameThread(-1)}
                  aria-label="Previous exchange of the thread (K)"
                  title={
                    sameThread(-1)
                      ? `Previous exchange of the thread: ${nameOf(sameThread(-1)!)} (K)`
                      : 'The first exchange of the thread'
                  }
                  data-testid="detail-previous"
                  onClick={() => sameThread(-1) && props.onOpenExchange(sameThread(-1)!)}
                >
                  ◀
                </button>
                <span class="font-mono font-semibold">#{d().summary.seq}</span>
                <button
                  type="button"
                  class={STEP_BUTTON}
                  disabled={!sameThread(1)}
                  aria-label="Next exchange of the thread (J)"
                  title={
                    sameThread(1)
                      ? `Next exchange of the thread: ${nameOf(sameThread(1)!)} (J)`
                      : 'The last exchange of the thread'
                  }
                  data-testid="detail-next"
                  onClick={() => sameThread(1) && props.onOpenExchange(sameThread(1)!)}
                >
                  ▶
                </button>
              </span>
              <span
                class="rounded px-1 text-[11px]"
                style={laneChipStyle(props.row?.thread?.lane ?? 0)}
              >
                {shortThread(props.row?.thread?.label)}
              </span>
              <span
                class="order-last min-w-0 basis-full truncate text-secondary"
                title={`${d().summary.model ?? ''}\n${header().join(' · ')}`}
                data-testid="detail-facts"
              >
                {header().join(' · ')}
              </span>
              <span class="ml-auto flex items-center gap-0.5">
                <button
                  ref={copyButton}
                  type="button"
                  class={textButton(props.copyOpen)}
                  aria-haspopup="menu"
                  aria-expanded={props.copyOpen}
                  title="Copy (c)"
                  data-testid="detail-copy"
                  onClick={() => props.onCopyOpen(!props.copyOpen)}
                >
                  Copy ▾
                </button>
                <Show when={!props.maximized}>
                  <button
                    type="button"
                    class={STEP_BUTTON}
                    title="Maximize the detail (z)"
                    aria-label="Maximize the detail"
                    onClick={() => props.onMaximize()}
                  >
                    ⤢
                  </button>
                </Show>
              </span>
            </div>
            <Show when={props.copyOpen && copyButton}>
              <PopupMenu
                anchor={copyButton!}
                onClose={() => props.onCopyOpen(false)}
                label="Copy"
                testId="detail-copy-menu"
              >
                <For
                  each={
                    [
                      ['curl', 'as cURL (headers redacted)'],
                      ['request', 'request JSON'],
                      ['response', 'response JSON'],
                      ['id', 'exchange id'],
                      ['link', 'link to this exchange'],
                    ] as [CopyKind, string][]
                  }
                >
                  {([kind, label]) => (
                    <MenuItem
                      testId={`detail-copy-${kind}`}
                      onSelect={() => {
                        props.onCopy(kind);
                        props.onCopyOpen(false);
                      }}
                    >
                      Copy {label}
                    </MenuItem>
                  )}
                </For>
              </PopupMenu>
            </Show>
            <div
              class="flex flex-none items-end gap-1 overflow-x-auto border-b border-bdr-subtle px-2"
              role="tablist"
              aria-label="Exchange detail tabs"
            >
              <For each={DETAIL_TABS}>
                {([id, label], index) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={props.tab === id}
                    aria-keyshortcuts={String(index() + 1)}
                    class={`-mb-px flex h-7 shrink-0 items-center whitespace-nowrap border-b-2 px-2 text-xs transition-colors ${props.tab === id ? TAB_SELECTED : TAB_IDLE}`}
                    data-tab={id}
                    onClick={() => props.onTab(id)}
                  >
                    {label}
                  </button>
                )}
              </For>
            </div>
            <Show when={props.loading}>
              <div
                class="h-0.5 flex-none overflow-hidden bg-brand/20"
                role="progressbar"
                aria-label="Loading the exchange"
                data-testid="detail-progress"
              >
                <div class="h-full w-1/3 animate-pulse bg-brand" />
              </div>
            </Show>
            <Show when={props.error}>
              <div class="flex-none p-2">
                <DetailError
                  message={props.error!}
                  onRetry={props.onRetry}
                  id={props.row?.summary.id}
                />
              </div>
            </Show>
            <div
              class="min-h-0 flex-1 overflow-auto"
              classList={{ 'opacity-50': props.loading }}
              role="tabpanel"
            >
              <ExchangeName.Provider value={nameOf}>
                <Switch>
                  <Match when={props.tab === 'turn'}>
                    <TurnTab
                      detail={d()}
                      delta={delta()!}
                      links={links()}
                      retriedAs={retriedAs()}
                      onOpenExchange={props.onOpenExchange}
                      onShowDiff={() => props.onTab('diff')}
                    />
                  </Match>
                  <Match when={props.tab === 'conversation'}>
                    <ConversationTab
                      detail={d()}
                      links={links()}
                      onOpenExchange={props.onOpenExchange}
                    />
                  </Match>
                  <Match when={props.tab === 'request'}>
                    <BodyViewer
                      part={d().request}
                      what="request"
                      absentReason={noBodyReason(d())}
                    />
                  </Match>
                  <Match when={props.tab === 'response'}>
                    <BodyViewer
                      part={d().response}
                      what="response"
                      assembled={d().responseContent}
                      absentReason={noBodyReason(d())}
                    />
                  </Match>
                  <Match when={props.tab === 'timing'}>
                    <TimingTab
                      detail={d()}
                      row={props.row}
                      rows={props.rows}
                      utc={props.utc}
                      onOpenExchange={props.onOpenExchange}
                    />
                  </Match>
                  <Match when={props.tab === 'diff'}>
                    <DiffTab
                      detail={d()}
                      other={props.compare}
                      otherLoading={props.compareLoading}
                      rows={props.rows}
                      onCompare={props.onCompare}
                      picked={props.comparePicked}
                    />
                  </Match>
                </Switch>
              </ExchangeName.Provider>
            </div>
          </>
        )}
      </Show>
    </div>
  );
}

export function DetailError(props: {
  message: string;
  onRetry: () => void;
  id?: string | undefined;
}): JSX.Element {
  return (
    <div
      class="flex items-center gap-2 rounded-md border border-status-error/40 bg-status-error-bg px-2 py-1 text-xs text-status-error-text"
      role="alert"
      data-testid="detail-error"
    >
      <span aria-hidden="true">⚠</span>
      <span>
        Could not read {props.id ? <span class="font-mono">{props.id}</span> : 'the exchange'}:{' '}
        {props.message}
      </span>
      <button
        type="button"
        class="btn btn-secondary btn-sm ml-auto"
        onClick={() => props.onRetry()}
      >
        Retry
      </button>
    </div>
  );
}

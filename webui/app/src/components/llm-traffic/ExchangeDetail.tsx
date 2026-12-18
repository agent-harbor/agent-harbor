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
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';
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

export type DetailTab = 'turn' | 'conversation' | 'request' | 'response' | 'timing' | 'diff';

/** The detail's tabs, in order (the keys 1 – 6), with their names. */
export const DETAIL_TABS: readonly (readonly [DetailTab, Msg])[] = [
  ['turn', t({ ctx: 'traffic detail tab' })`Turn`],
  ['conversation', t({ ctx: 'traffic detail tab' })`Conversation`],
  ['request', t({ ctx: 'traffic detail tab' })`Request`],
  ['response', t({ ctx: 'traffic detail tab' })`Response`],
  ['timing', t({ ctx: 'traffic detail tab' })`Timing`],
  ['diff', t({ ctx: 'traffic detail tab' })`Diff`],
];

/** The Copy menu's entries: what each copies. */
const COPY_ITEMS: readonly (readonly [CopyKind, Msg])[] = [
  ['curl', t`Copy as cURL (headers redacted)`],
  ['request', t`Copy request JSON`],
  ['response', t`Copy response JSON`],
  ['id', t`Copy exchange id`],
  ['link', t`Copy link to this exchange`],
];

/** The duration fact, with the wait for the first byte when known. */
function durationFact(duration: string, wait: number | undefined): string {
  if (wait === undefined) return duration;
  return format(
    t({
      comment: 'duration such as 1.2s; wait in milliseconds',
    })`${duration} (first byte ${wait} ms)`,
  );
}

/** The prompt fact: its size, its cached share and its growth since the thread's previous exchange. */
function promptFact(total: string, share: number, growth: string | undefined): string {
  return growth === undefined
    ? format(
        t({
          comment: 'total is a compact token count; share is a percentage',
        })`${total} prompt (${share}% cached)`,
      )
    : format(
        t({
          comment: 'total is a compact token count; share is a percentage; growth such as +1.2k',
        })`${total} prompt (${share}% cached) ${growth}`,
      );
}

function outputFact(count: string): string {
  return format(t({ comment: 'count is a compact output token count' })`${count} out`);
}

function positionText(seq: number | string, count: number): string {
  return format(t({ comment: 'exchange number of the visible count' })`#${seq} of ${count}`);
}

function previousTitle(name: string): string {
  return format(
    t({ comment: 'name is an exchange such as #4' })`Previous exchange of the thread: ${name} (K)`,
  );
}

function nextTitle(name: string): string {
  return format(
    t({ comment: 'name is an exchange such as #4' })`Next exchange of the thread: ${name} (J)`,
  );
}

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

/**
 * `◀ ▶` and maximize: a 24 px square in the toolbar toggles' bordered look
 * (VIEW-25, WUI-HF-8), so the header's actions read as buttons at rest.
 */
const STEP_BUTTON = 'btn btn-secondary btn-sm w-6 flex-none px-0 text-[11px]';
/** A text action of the header (Copy ▾, Show list): the same look, sized by its label. */
const textButton = (on = false) =>
  `btn btn-secondary btn-sm flex-none gap-1 ${on ? 'bg-surface-hover text-heading' : ''}`;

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
    return seq !== undefined ? `#${seq}` : format(t`another exchange`);
  };
  const header = () => {
    const summary = s();
    const row = props.row;
    if (!summary) return [];
    const parts: string[] = [];
    parts.push(modelLabel(summary.model) || '–');
    parts.push(stateLabel(summary));
    const wait = waitMs(summary);
    parts.push(durationFact(formatSeconds(summary.durationMs), wait));
    if (row?.prompt) {
      const share = Math.round(cachedShare(row.prompt) * 100);
      const growth =
        row.growth !== undefined
          ? `${row.growth >= 0 ? '+' : '−'}${compactNumber(Math.abs(row.growth))}`
          : undefined;
      parts.push(promptFact(compactNumber(row.prompt.total), share, growth));
    }
    if (summary.usage?.outputTokens !== undefined)
      parts.push(outputFact(compactNumber(summary.usage.outputTokens)));
    if (summary.costUsd !== undefined) parts.push(formatCost(summary.costUsd));
    return parts;
  };
  const sameThread = (by: -1 | 1) => (by < 0 ? props.row?.previousId : props.row?.nextId);
  return (
    <div
      class="flex h-full min-h-0 flex-col"
      data-testid="llm-traffic-detail"
      aria-label={format(t`Exchange detail`)}
    >
      <Show when={props.maximized}>
        <div
          class="flex flex-none items-center gap-2 border-b border-bdr-subtle px-2 py-0.5 text-[11px] text-secondary"
          data-testid="detail-strip"
        >
          <button
            type="button"
            class={STEP_BUTTON}
            aria-label={format(t`Previous exchange (k)`)}
            disabled={props.position.index <= 0}
            onClick={() => props.onStep(-1)}
          >
            ◀
          </button>
          <span class="font-mono">{positionText(s()?.seq ?? '–', props.position.count)}</span>
          <button
            type="button"
            class={STEP_BUTTON}
            aria-label={format(t`Next exchange (j)`)}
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
            title={format(t`Show the list (z)`)}
          >
            {format(t`Show list`)}
          </button>
        </div>
      </Show>
      <Show
        when={detail()}
        fallback={
          <div class="p-3 text-xs text-secondary">
            <Show
              when={props.error}
              fallback={
                props.loading ? format(t`Loading the exchange…`) : format(t`Select an exchange.`)
              }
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
              <span class="flex items-center gap-1">
                <button
                  type="button"
                  class={STEP_BUTTON}
                  disabled={!sameThread(-1)}
                  aria-label={format(t`Previous exchange of the thread (K)`)}
                  title={
                    sameThread(-1)
                      ? previousTitle(nameOf(sameThread(-1)!))
                      : format(t`The first exchange of the thread`)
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
                  aria-label={format(t`Next exchange of the thread (J)`)}
                  title={
                    sameThread(1)
                      ? nextTitle(nameOf(sameThread(1)!))
                      : format(t`The last exchange of the thread`)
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
              <span class="ms-auto flex items-center gap-1">
                <button
                  ref={copyButton}
                  type="button"
                  class={textButton(props.copyOpen)}
                  aria-haspopup="menu"
                  aria-expanded={props.copyOpen}
                  title={format(t`Copy (c)`)}
                  data-testid="detail-copy"
                  onClick={() => props.onCopyOpen(!props.copyOpen)}
                >
                  {format(t`Copy ▾`)}
                </button>
                <Show when={!props.maximized}>
                  <button
                    type="button"
                    class={STEP_BUTTON}
                    title={format(t`Maximize the detail (z)`)}
                    aria-label={format(t`Maximize the detail`)}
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
                label={format(t({ ctx: 'verb' })`Copy`)}
                testId="detail-copy-menu"
              >
                <For each={COPY_ITEMS}>
                  {([kind, label]) => (
                    <MenuItem
                      testId={`detail-copy-${kind}`}
                      onSelect={() => {
                        props.onCopy(kind);
                        props.onCopyOpen(false);
                      }}
                    >
                      {format(label)}
                    </MenuItem>
                  )}
                </For>
              </PopupMenu>
            </Show>
            <div
              class="flex flex-none items-end gap-1 overflow-x-auto border-b border-bdr-subtle px-2"
              role="tablist"
              aria-label={format(t`Exchange detail tabs`)}
            >
              <For each={DETAIL_TABS}>
                {([id, label], index) => (
                  <button
                    type="button"
                    role="tab"
                    aria-selected={props.tab === id}
                    aria-keyshortcuts={String(index() + 1)}
                    class="tab -mb-px"
                    data-tab={id}
                    onClick={() => props.onTab(id)}
                  >
                    {format(label)}
                  </button>
                )}
              </For>
            </div>
            <Show when={props.loading}>
              <div
                class="h-0.5 flex-none overflow-hidden bg-brand/20"
                role="progressbar"
                aria-label={format(t`Loading the exchange`)}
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

/** Why the detail could not be read: the exchange's id (data) when known, and the server's message. */
function detailErrorText(id: string | undefined, message: string): string {
  return id
    ? format(
        t({
          comment: 'id is the exchange id; message is the server error',
        })`Could not read ${id}: ${message}`,
      )
    : format(
        t({ comment: 'message is the server error' })`Could not read the exchange: ${message}`,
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
      <span>{detailErrorText(props.id, props.message)}</span>
      <button
        type="button"
        class="btn btn-secondary btn-sm ms-auto"
        onClick={() => props.onRetry()}
      >
        {format(t`Retry`)}
      </button>
    </div>
  );
}

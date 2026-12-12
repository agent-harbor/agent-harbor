/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Diff tab (specs/LLM-Traffic-Visualizer.md LTV-AREQ4): the request
 * against the previous request of its thread, or any exchange picked with
 * "Compare with…": a structural diff over the messages, with a line diff
 * inside a changed block.
 */

import { createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import { modelLabel } from '@agent-harbor/webui-shared/lib/model-display-name';

import type { LlmTrafficExchangeDetail, LlmTrafficMessage } from '@agent-harbor/rest-client';

import { compactNumber, type TrafficRow } from '~/viewmodel/llm-traffic-table';
import {
  diffSummary,
  lineDiff,
  messageDiff,
  messageText,
  type DiffEntry,
} from '~/viewmodel/llm-traffic-turn';
import { MenuItem, PopupMenu } from './TrafficToolbar';

const entryMessage = (entry: DiffEntry): LlmTrafficMessage =>
  entry.kind === 'changed' ? entry.after : entry.message;
const changedPair = (entry: DiffEntry): [LlmTrafficMessage, LlmTrafficMessage] =>
  entry.kind === 'changed' ? [entry.before, entry.after] : [entry.message, entry.message];

function DiffBlock(props: { entry: DiffEntry }): JSX.Element {
  const [open, setOpen] = createSignal(props.entry.kind !== 'same');
  const e = () => props.entry;
  const label = () => {
    const x = e();
    switch (x.kind) {
      case 'same':
        return `#${x.b + 1} ${x.message.role}`;
      case 'added':
        return `+ #${x.b + 1} ${x.message.role}`;
      case 'removed':
        return `− #${x.a + 1} ${x.message.role}`;
      default:
        return `~ #${x.a + 1} → #${x.b + 1} ${x.after.role}`;
    }
  };
  const tone = () =>
    ({
      same: 'text-muted',
      added: 'text-status-success',
      removed: 'text-status-error-text',
      changed: 'text-status-warning-text',
    })[e().kind];
  const firstLine = () => {
    const x = e();
    const text = x.kind === 'changed' ? messageText(x.after) : messageText(x.message);
    return text.split('\n')[0]?.slice(0, 120) ?? '';
  };
  return (
    <div data-diff={e().kind}>
      <button
        type="button"
        class={`flex w-full items-center gap-2 py-0.5 text-start font-mono text-[11px] ${tone()}`}
        onClick={() => setOpen(v => !v)}
      >
        <span>{open() ? '▾' : '▸'}</span>
        <span class="flex-none" dir="ltr">
          {label()}
        </span>
        <span class="truncate text-muted" dir="auto">
          {firstLine()}
        </span>
      </button>
      <Show when={open()}>
        <Show
          when={e().kind === 'changed'}
          fallback={
            <pre
              class="ms-4 max-h-60 overflow-auto whitespace-pre-wrap break-words font-mono text-[11px]"
              dir="auto"
            >
              {messageText(entryMessage(e()))}
            </pre>
          }
        >
          <pre class="ms-4 max-h-80 overflow-auto font-mono text-[11px]" dir="ltr">
            <For
              each={lineDiff(messageText(changedPair(e())[0]), messageText(changedPair(e())[1]))}
            >
              {line => (
                <div
                  class="whitespace-pre-wrap break-words"
                  classList={{
                    'bg-status-success/10 text-status-success': line.op === 'add',
                    'bg-status-error/10 text-status-error-text': line.op === 'del',
                  }}
                >
                  {line.op === 'add' ? '+ ' : line.op === 'del' ? '− ' : '  '}
                  {line.text}
                </div>
              )}
            </For>
          </pre>
        </Show>
      </Show>
    </div>
  );
}

/** What the diff compares with: the other exchange's number, or nothing. */
function comparedWithText(seq: number | undefined, picked: boolean): string {
  if (seq === undefined)
    return picked
      ? format(t`Compared with nothing`)
      : format(t`Compared with nothing (the previous request of the thread)`);
  const number = `#${seq}`;
  return picked
    ? format(t({ comment: 'number is an exchange number such as #4' })`Compared with ${number}`)
    : format(
        t({
          comment: 'number is an exchange number such as #4',
        })`Compared with ${number} (the previous request of the thread)`,
      );
}

function loadingText(seq: number | undefined): string {
  const number = seq ?? '';
  return format(t({ comment: 'number is an exchange sequence number' })`Loading #${number}…`);
}

function unchangedToggleText(showing: boolean, count: number): string {
  return showing
    ? format(tn('hide {$count} unchanged message', 'hide {$count} unchanged messages', { count }))
    : format(tn('show {$count} unchanged message', 'show {$count} unchanged messages', { count }));
}

export function DiffTab(props: {
  detail: LlmTrafficExchangeDetail;
  /** The exchange compared with: the previous of the thread, or the one picked. */
  other: LlmTrafficExchangeDetail | undefined;
  otherLoading: boolean;
  rows: readonly TrafficRow[];
  onCompare: (id: string | undefined) => void;
  picked: boolean;
}): JSX.Element {
  let compareButton: HTMLButtonElement | undefined;
  const [pickOpen, setPickOpen] = createSignal(false);
  const [showSame, setShowSame] = createSignal(false);
  const diff = createMemo(() => messageDiff(props.other?.conversation, props.detail.conversation));
  const entries = createMemo(() =>
    diff().entries.filter(entry => showSame() || entry.kind !== 'same'),
  );
  const unchanged = () => diff().entries.length - entries().length;
  return (
    <div class="flex flex-col gap-2 p-2 text-xs" data-testid="diff-tab">
      <div class="flex flex-wrap items-center gap-2">
        <span class="text-secondary">
          {comparedWithText(props.other?.summary.seq, props.picked)}
        </span>
        <button
          ref={compareButton}
          type="button"
          aria-haspopup="menu"
          class="rounded-md px-2 py-0.5 text-[11px] text-secondary hover:bg-surface-hover hover:text-primary"
          onClick={() => setPickOpen(v => !v)}
        >
          {format(t`Compare with…`)}
        </button>
        <Show when={props.picked}>
          <button
            type="button"
            class="text-[11px] text-brand hover:underline"
            onClick={() => props.onCompare(undefined)}
          >
            {format(t`previous of the thread`)}
          </button>
        </Show>
      </div>
      <Show when={pickOpen() && compareButton}>
        <PopupMenu
          anchor={compareButton!}
          onClose={() => setPickOpen(false)}
          label={format(t`Compare with`)}
          align="left"
        >
          <div class="max-h-72 overflow-y-auto">
            <For each={props.rows.filter(row => row.summary.id !== props.detail.summary.id)}>
              {row => (
                <MenuItem
                  onSelect={() => {
                    props.onCompare(row.summary.id);
                    setPickOpen(false);
                  }}
                >
                  <span dir="ltr">
                    #{row.summary.seq} · {row.thread?.label} · {modelLabel(row.summary.model)} ·{' '}
                    {compactNumber(row.prompt?.total)}
                  </span>
                </MenuItem>
              )}
            </For>
          </div>
        </PopupMenu>
      </Show>
      <Show
        when={props.detail.conversation}
        fallback={<p class="text-muted">{format(t`The request has no parsed body to compare.`)}</p>}
      >
        <Show
          when={props.other || props.otherLoading}
          fallback={
            <p class="text-muted">
              {format(t`The thread's first request: nothing before it to compare with.`)}
            </p>
          }
        >
          <Show
            when={!props.otherLoading}
            fallback={<p class="text-muted">{loadingText(props.other?.summary.seq)}</p>}
          >
            <p class="font-mono text-[11px] text-secondary" data-testid="diff-summary" dir="ltr">
              {diffSummary(diff())}
            </p>
            <For each={entries()}>{entry => <DiffBlock entry={entry} />}</For>
            <Show when={unchanged() > 0}>
              <button
                type="button"
                class="self-start text-[11px] text-brand hover:underline"
                onClick={() => setShowSame(v => !v)}
              >
                {unchangedToggleText(showSame(), unchanged())}
              </button>
            </Show>
          </Show>
        </Show>
      </Show>
    </div>
  );
}

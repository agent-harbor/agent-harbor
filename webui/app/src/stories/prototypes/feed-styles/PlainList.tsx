/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A plain, unstyled rendering of the prototype model: one line per item,
 * its mark, author, title and detail, clamped output with `… +N lines`,
 * expandable children. The placeholder each style starts from, and a
 * debugging view of `toFeedItems`. It honours the renderer contract
 * (styles.ts): `data-row-kind` and `data-row-id` on every row.
 */

import { For, Show } from 'solid-js';

import { AuthorMark, authorColor } from './marks';
import type { FeedItem } from './model';
import type { FeedRendererProps } from './styles';
import { shownLines, type Expansion } from './useExpansion';

function Row(props: { item: FeedItem; expansion: Expansion }) {
  const item = () => props.item;
  const output = () => shownLines(item(), props.expansion);
  const expandable = () => item().children.length > 0;
  return (
    <div
      data-row-kind={item().kind}
      data-row-id={item().id}
      data-author={item().author.role}
      class="text-xs"
      style={{ 'padding-left': `${item().depth * 16}px` }}
    >
      <div class="flex items-start gap-2 py-0.5">
        <button
          type="button"
          class="min-w-0 flex-1 text-left"
          disabled={!expandable()}
          onClick={() => props.expansion.toggle(item().id)}
        >
          <Show when={expandable()}>
            <span class="text-secondary">
              {props.expansion.isExpanded(item().id) ? '▾ ' : '▸ '}
            </span>
          </Show>
          <span class="text-secondary">[{item().kind}] </span>
          <span style={{ color: authorColor(item().author) }}>{item().author.name}: </span>
          <span title={item().fullPath}>{item().title}</span>
          <Show when={item().detail}>
            <span class="text-secondary"> — {item().detail}</span>
          </Show>
        </button>
        <Show when={item().showMark}>
          <AuthorMark author={item().author} model={item().model} />
        </Show>
      </div>
      <Show when={item().kind !== 'message' && item().kind !== 'user' && output().lines.length}>
        <pre class="overflow-x-auto pl-4 font-mono text-[11px] text-secondary">
          {output().lines.join('\n')}
        </pre>
      </Show>
      <Show when={item().moreLines > 0}>
        <button
          type="button"
          class="pl-4 text-[11px] text-secondary underline"
          onClick={() => props.expansion.toggleFull(item().id)}
        >
          {props.expansion.isFull(item().id) ? 'less' : `… +${item().moreLines} lines`}
        </button>
      </Show>
      <Show when={expandable() && props.expansion.isExpanded(item().id)}>
        <For each={item().children}>
          {child => <Row item={child} expansion={props.expansion} />}
        </For>
      </Show>
    </div>
  );
}

/** The placeholder renderer: a plain list (styles replace it with their own). */
export function PlainList(props: FeedRendererProps & { label: string }) {
  return (
    <div class="flex flex-col gap-1 p-3" data-testid="proto-plain-list">
      <p class="pb-2 text-xs text-secondary">
        {props.label}: placeholder renderer ({props.items.length} rows)
      </p>
      <For each={props.items}>{item => <Row item={item} expansion={props.expansion} />}</For>
    </div>
  );
}

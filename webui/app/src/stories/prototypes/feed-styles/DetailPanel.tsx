/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Ladder step 2, details (FST-24/25): the entry's `facts` as a flat,
 * hairline-separated section — no card of its own — holding a two-column
 * definition list (labels `--fd-label-size` muted, values
 * `--fd-value-size`; mono values in JetBrains Mono; long values and JSON
 * wrapped with a hanging indent (`IndentedLines`), never clipped sideways,
 * in a block ≤ `--fd-details-max` tall, its Copy button at the block's
 * top-right in a reserved gutter so it covers no text), and the actions:
 * Full output (the production `OutputInspectionModal`), Copy, Raw event
 * (steps to 3) and, for technical / LLM rows, Open in RAW LLM. A style
 * re-adds a surface with `--fd-block-surface` / `--fd-block-border` /
 * `--fd-block-radius` / `--fd-block-pad` (feed-detail.css).
 */

import { For, Show, createSignal } from 'solid-js';

import { OutputInspectionModal } from '@agent-harbor/webui-shared/components/task-details/OutputInspectionModal';

import { createCopy } from './copy';
import { IndentedLines } from './RawEvent';
import './feed-detail.css';
import { isStderrLine, type FeedFact, type FeedItem } from './model';
import type { Expansion } from './useExpansion';

export interface DetailPanelProps {
  item: FeedItem;
  expansion: Expansion;
  /** Open in RAW LLM at the entry's time (a no-op in the prototype). */
  onOpenInRawLlm?: ((atMs: number) => void) | undefined;
  class?: string;
}

/** A value that needs its own scrolling block: several lines, or long. */
const isLong = (fact: FeedFact) => fact.value.includes('\n') || fact.value.length > 160;

/** A technical row, or one built from LLM traffic: it has a RAW LLM counterpart. */
export function hasLlmTraffic(item: FeedItem): boolean {
  return (
    item.kind === 'technical' ||
    item.rawEvents.some(event => {
      const type = (event as { type?: unknown }).type;
      return typeof type === 'string' && /^llm_/.test(type);
    })
  );
}

/** The entry as text (facts, then its text): what Copy puts on the clipboard. */
export function detailsText(item: FeedItem): string {
  const facts = item.facts.map(fact => `${fact.label}: ${fact.value}`).join('\n');
  return item.text ? `${facts}\n\n${item.text}` : facts;
}

/** A long value's Copy: top-right inside its block, in the block's right gutter (covers no text). */
function CopyFact(props: { fact: FeedFact }) {
  const [copied, copy] = createCopy();
  return (
    <button
      type="button"
      class="fd-link fd-pre-copy"
      aria-label={`Copy ${props.fact.label}`}
      onClick={() => copy(props.fact.value)}
    >
      {copied() ? 'Copied' : 'Copy'}
    </button>
  );
}

export function DetailPanel(props: DetailPanelProps) {
  const [inspecting, setInspecting] = createSignal(false);
  const [copied, copy] = createCopy();
  const output = () => props.item.output || (props.item.kind === 'command' ? props.item.text : '');
  return (
    <section
      data-testid="fd-details"
      class={`fd-panel${props.class ? ` ${props.class}` : ''}`}
      aria-label="Entry details"
    >
      <div class="fd-panel-head">
        <span class="fd-panel-title">Details</span>
      </div>
      <dl class="fd-facts">
        <For each={props.item.facts}>
          {fact => (
            <>
              <dt>{fact.label}</dt>
              <dd classList={{ 'fd-mono': fact.mono === true && !isLong(fact) }} title={fact.title}>
                <Show when={isLong(fact)} fallback={fact.value}>
                  <div class="fd-pre-box">
                    <pre class="fd-pre" data-testid="fd-fact-pre" tabindex="0">
                      <IndentedLines text={fact.value} />
                    </pre>
                    <CopyFact fact={fact} />
                  </div>
                </Show>
              </dd>
            </>
          )}
        </For>
      </dl>
      <div class="fd-actions">
        <button
          type="button"
          class="fd-action"
          data-testid="fd-full-output"
          disabled={!output()}
          onClick={() => setInspecting(true)}
        >
          Full output
        </button>
        <button type="button" class="fd-action" onClick={() => copy(detailsText(props.item))}>
          {copied() ? 'Copied' : 'Copy'}
        </button>
        <button
          type="button"
          class="fd-action"
          data-testid="fd-show-raw"
          onClick={() => props.expansion.setLevel(props.item.id, 3)}
        >
          Raw event
        </button>
        <Show when={hasLlmTraffic(props.item)}>
          <button
            type="button"
            class="fd-action"
            onClick={() => props.onOpenInRawLlm?.(props.item.startMs)}
          >
            Open in RAW LLM
          </button>
        </Show>
      </div>
      {/* The inspector reads `isOpen` once: mount it only while it is open. */}
      <Show when={inspecting()}>
        <OutputInspectionModal
          isOpen
          onClose={() => setInspecting(false)}
          command={props.item.command ?? props.item.title}
          lines={output()
            .split('\n')
            .map(line => ({ content: line, isStderr: isStderrLine(line) }))}
          totalBytes={new TextEncoder().encode(output()).length}
          exitCode={props.item.exitCode ?? 0}
        />
      </Show>
    </section>
  );
}

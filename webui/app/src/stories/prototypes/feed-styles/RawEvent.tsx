/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Ladder step 3, raw (FST-24): the entry's source wire event(s) exactly as
 * received, as formatted JSON tinted with the `--fd-json-*` tokens, in the
 * same flat, hairline-separated section as the details (no card of its
 * own; `--fd-block-*` re-add one), lines wrapped (never clipped sideways),
 * scrolling inside ≤ `--fd-raw-max` (FST-26), with Copy in its heading.
 * Every line is its own block with a hanging indent (`IndentedLines`): a
 * long string that wraps continues at its line's indent + 2ch, so the JSON
 * structure stays readable.
 */

import { For, type JSX } from 'solid-js';

import { createCopy } from './copy';
import './feed-detail.css';

export interface RawEventProps {
  events: readonly unknown[];
  class?: string;
}

type Part = { text: string; cls?: string };

const TOKEN =
  /("(?:[^"\\]|\\.)*")(\s*:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)|\b(true|false|null)\b|([{}[\],])/g;

/** Pretty JSON split into tinted parts (keys, strings, numbers, literals, punctuation). */
export function jsonParts(value: unknown): Part[] {
  let text: string;
  try {
    text = JSON.stringify(value, null, 2) ?? String(value);
  } catch {
    text = String(value);
  }
  const parts: Part[] = [];
  let last = 0;
  for (const m of text.matchAll(TOKEN)) {
    const at = m.index ?? 0;
    if (at > last) parts.push({ text: text.slice(last, at) });
    if (m[1] !== undefined) {
      parts.push({ text: m[1], cls: m[2] !== undefined ? 'fd-json-key' : 'fd-json-string' });
      if (m[2] !== undefined) parts.push({ text: m[2], cls: 'fd-json-punct' });
    } else if (m[3] !== undefined) parts.push({ text: m[3], cls: 'fd-json-number' });
    else if (m[4] !== undefined) parts.push({ text: m[4], cls: 'fd-json-literal' });
    else parts.push({ text: m[5]!, cls: 'fd-json-punct' });
    last = at + m[0].length;
  }
  if (last < text.length) parts.push({ text: text.slice(last) });
  return parts;
}

/** Parts split into lines; each line's leading spaces become its indent (in ch). */
export function partLines(parts: readonly Part[]): { indent: number; parts: Part[] }[] {
  const lines: { indent: number; parts: Part[] }[] = [{ indent: 0, parts: [] }];
  for (const part of parts) {
    part.text.split('\n').forEach((piece, i) => {
      if (i > 0) lines.push({ indent: 0, parts: [] });
      if (piece) lines[lines.length - 1]!.parts.push({ ...part, text: piece });
    });
  }
  for (const line of lines) {
    const first = line.parts[0];
    if (!first || first.cls) continue;
    const lead = /^ */.exec(first.text)![0].length;
    line.indent = lead;
    first.text = first.text.slice(lead);
    if (!first.text) line.parts.shift();
  }
  return lines;
}

/**
 * Text (or tinted parts) as one block per line with a hanging indent:
 * `padding-left: indent + 2ch; text-indent: -2ch`, so a wrapped
 * continuation keeps the line's indent (+ 2ch) instead of running flush
 * left. Used by `RawEvent` and the details' long values.
 */
export function IndentedLines(props: { text?: string; parts?: readonly Part[] }): JSX.Element {
  const lines = () => partLines(props.parts ?? [{ text: props.text ?? '' }]);
  return (
    <For each={lines()}>
      {line => (
        <span class="fd-line" style={{ 'padding-left': `${line.indent + 2}ch` }}>
          <For each={line.parts}>
            {part => (part.cls ? <span class={part.cls}>{part.text}</span> : part.text)}
          </For>
          {line.parts.length ? '' : '\u200b'}
        </span>
      )}
    </For>
  );
}

export function RawEvent(props: RawEventProps) {
  const [copied, copy] = createCopy();
  const value = () => (props.events.length === 1 ? props.events[0] : props.events);
  return (
    <section
      data-testid="fd-raw"
      class={`fd-panel${props.class ? ` ${props.class}` : ''}`}
      aria-label="Raw events"
    >
      <div class="fd-panel-head">
        <span class="fd-panel-title">
          Raw {props.events.length === 1 ? 'event' : `events (${props.events.length})`}
        </span>
        <button
          type="button"
          class="fd-link"
          onClick={() => copy(JSON.stringify(value(), null, 2) ?? '')}
        >
          {copied() ? 'Copied' : 'Copy'}
        </button>
      </div>
      <pre class="fd-raw-body" tabindex="0" aria-label="Raw event JSON">
        <IndentedLines parts={jsonParts(value())} />
      </pre>
    </section>
  );
}

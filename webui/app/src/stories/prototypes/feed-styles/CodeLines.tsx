/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A line-numbered code block (feed-styles.md FST-B-24): file text, command
 * output, pipe bytes and stage output. The gutter is shown at rest and open
 * and its width is reserved for the LARGEST line number of the full content
 * (`gutterDigits`), so expanding a block never moves a visible line: content
 * only grows downward. Gutter cells carry `data-ln`; numbers are tabular.
 * stderr lines carry a gutter mark (`!`, not colour alone) and the error
 * tint. Long lines scroll horizontally inside the block, never the page.
 */

import { For, Show } from 'solid-js';
import './code-lines.css';

export interface CodeLinesProps {
  /** The lines to show (already sliced to what is visible). */
  lines: string[];
  /** The number of the first shown line (default 1). */
  firstLine?: number;
  /** Digits of the largest line number of the FULL content (gutter width). */
  gutterDigits: number;
  /** 0-based indexes (into `lines`) of stderr lines. */
  stderr?: ReadonlySet<number>;
  /** `rest` (a clamped preview) or `open`; the geometry is the same. */
  tone?: 'rest' | 'open';
  /** Diff signs per line (`+`, `-`, ` `): a sign cell and the add / delete tint. */
  signs?: readonly ('+' | '-' | ' ')[];
  /** Extra class on the root (layout from the caller). */
  class?: string;
}

/** Digit count of a line number (≥ 1). */
export function digitsOf(n: number): number {
  return String(Math.max(1, Math.floor(n))).length;
}

export function CodeLines(props: CodeLinesProps) {
  const first = () => props.firstLine ?? 1;
  const anyStderr = () => (props.stderr?.size ?? 0) > 0;
  return (
    <div
      class={`cl${props.class ? ` ${props.class}` : ''}`}
      data-code-lines=""
      data-tone={props.tone ?? 'open'}
      data-has-stderr={anyStderr() ? '' : undefined}
      style={{ '--cl-digits': `${Math.max(1, props.gutterDigits)}` }}
    >
      <div class="cl-scroll" tabindex={-1}>
        <For each={props.lines}>
          {(line, i) => {
            const err = () => props.stderr?.has(i()) ?? false;
            const sign = () => props.signs?.[i()];
            return (
              <div
                class="cl-line"
                data-stderr={err() ? '' : undefined}
                data-type={sign() && sign() !== ' ' ? sign() : undefined}
              >
                <span class="cl-mark" aria-hidden={err() ? undefined : 'true'}>
                  <Show when={err()}>
                    <span title="stderr" aria-label="stderr">
                      !
                    </span>
                  </Show>
                </span>
                <span class="cl-ln" data-ln={first() + i()} aria-hidden="true">
                  {first() + i()}
                </span>
                <Show when={props.signs}>
                  <span class="cl-sign" aria-hidden="true">
                    {sign() === '-' ? '−' : sign() === '+' ? '+' : ''}
                  </span>
                </Show>
                <span class="cl-text">{line === '' ? ' ' : line}</span>
              </div>
            );
          }}
        </For>
      </div>
    </div>
  );
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A line-numbered code block (activity-feed-gui.md FST-B-24): file text, command
 * output, pipe bytes and stage output. The gutter is shown at rest and open
 * and its width is reserved for the LARGEST line number of the full content
 * (`gutterDigits`), so expanding a block never moves a visible line: content
 * only grows downward. Gutter cells carry `data-ln`; numbers are tabular.
 * stderr lines carry a gutter mark (`!`, not colour alone) and the error
 * tint. Open, long lines scroll sideways inside the block (the gutter
 * stays), never the page, a fade on the clipped edge saying there is more;
 * at rest (`tone='rest'`) each line ends in an ellipsis instead, before a
 * reserved slot for the `tail` (FEED-65). Both keep every glyph's x and y.
 */

import { For, Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import { format, t } from '../../l10n';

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
  /** Shown at the right end of the last line (e.g. "… +7 lines"), over a fade. */
  tail?: JSX.Element;
  /** Extension class on the root (layout from the caller). */
  class?: string;
  /**
   * Soft-wrap long lines (added for PIPE's stage / pipe panels): each line
   * wraps with a hanging indent under its text, the mark and number only on
   * its first visual line; no sideways scroll. `signs` and `tail` are not
   * drawn in this mode.
   */
  wrap?: boolean;
  /**
   * What a line shows instead of its plain text (a line with clickable
   * marks); `undefined` shows the plain text. Receives the line and its
   * index into `lines`.
   */
  lineContent?: ((line: string, index: number) => JSX.Element | undefined) | undefined;
}

/** A line's text cell content: the caller's rendering of it, else the plain text. */
function lineText(props: CodeLinesProps, line: string, index: number): JSX.Element {
  return props.lineContent?.(line, index) ?? (line === '' ? ' ' : line);
}

/** "stderr", the standard error stream's name: the gutter mark's tooltip, the stage panel's fact. */
export const stderrLabel = () =>
  format(
    t({
      comment: 'the standard error stream of a command; usually kept as the technical term',
    })`stderr`,
  );

/** Digit count of a line number (≥ 1). */
export function digitsOf(n: number): number {
  return String(Math.max(1, Math.floor(n))).length;
}

/** `wrap`: one row per logical line, gutter cells beside wrapped text. */
function WrappedLines(props: CodeLinesProps) {
  const first = () => props.firstLine ?? 1;
  const err = (i: number) => props.stderr?.has(i) ?? false;
  return (
    <div
      class={`af-code${props.class ? ` ${props.class}` : ''}`}
      // Code, output and diffs read left to right in every locale.
      dir="ltr"
      data-code-lines=""
      data-wrap=""
      data-tone={props.tone ?? 'open'}
      data-has-stderr={(props.stderr?.size ?? 0) > 0 ? '' : undefined}
      style={{ '--af-code-digits': `${Math.max(1, props.gutterDigits)}` }}
    >
      <div class="af-code-rows">
        <For each={props.lines}>
          {(line, i) => (
            <div class="af-code-row" data-stderr={err(i()) ? '' : undefined}>
              <span
                class="af-code-mark"
                aria-hidden="true"
                title={err(i()) ? stderrLabel() : undefined}
              >
                {err(i()) ? '!' : ''}
              </span>
              <span class="af-code-ln" data-ln={first() + i()} aria-hidden="true">
                {first() + i()}
              </span>
              <span class="af-code-text">{lineText(props, line, i())}</span>
            </div>
          )}
        </For>
      </div>
    </div>
  );
}

export function CodeLines(props: CodeLinesProps) {
  if (props.wrap) return <WrappedLines {...props} />;
  const first = () => props.firstLine ?? 1;
  const anyStderr = () => (props.stderr?.size ?? 0) > 0;
  const [edges, setEdges] = createSignal({ left: false, right: false });
  let scroller: HTMLDivElement | undefined;
  /** Which edges hide text (a fade there says "more this way"). */
  const measure = () => {
    if (!scroller) return;
    const { scrollLeft, scrollWidth, clientWidth } = scroller;
    setEdges({ left: scrollLeft > 1, right: scrollLeft + clientWidth < scrollWidth - 1 });
  };
  onMount(() => {
    // Absent where nothing lays out (the server, jsdom): measured once.
    if (typeof ResizeObserver === 'undefined') return measure();
    // The observer's first report (after layout) measures: reading the box
    // here would lay the page out once per mounted block.
    const observer = new ResizeObserver(measure);
    if (scroller) {
      observer.observe(scroller);
      if (scroller.firstElementChild) observer.observe(scroller.firstElementChild);
    }
    onCleanup(() => observer.disconnect());
  });
  const kind = (i: number) => {
    const sign = props.signs?.[i];
    return sign && sign !== ' ' ? sign : undefined;
  };
  const err = (i: number) => props.stderr?.has(i) ?? false;
  return (
    <div
      class={`af-code${props.class ? ` ${props.class}` : ''}`}
      // Code, output and diffs read left to right in every locale.
      dir="ltr"
      data-code-lines=""
      data-tone={props.tone ?? 'open'}
      data-has-stderr={anyStderr() ? '' : undefined}
      data-has-tail={props.tail ? '' : undefined}
      data-fade-left={edges().left ? '' : undefined}
      data-fade-right={edges().right ? '' : undefined}
      style={{ '--af-code-digits': `${Math.max(1, props.gutterDigits)}` }}
    >
      {/* The gutter stays put (FST-B-24): only the text scrolls sideways. */}
      <div class="af-code-gutter" aria-hidden="true">
        <For each={props.lines}>
          {(_, i) => (
            <div class="af-code-g" data-stderr={err(i()) ? '' : undefined} data-type={kind(i())}>
              <span class="af-code-mark" title={err(i()) ? stderrLabel() : undefined}>
                {err(i()) ? '!' : ''}
              </span>
              <span class="af-code-ln" data-ln={first() + i()}>
                {first() + i()}
              </span>
              <Show when={props.signs}>
                <span class="af-code-sign">
                  {kind(i()) === '-' ? '−' : kind(i()) === '+' ? '+' : ''}
                </span>
              </Show>
            </div>
          )}
        </For>
      </div>
      <div
        ref={scroller}
        class="af-code-scroll"
        tabindex={edges().left || edges().right ? 0 : -1}
        aria-label={
          edges().left || edges().right ? format(t`Output (scrolls sideways)`) : undefined
        }
        onScroll={measure}
      >
        <div class="af-code-body">
          <For each={props.lines}>
            {(line, i) => (
              <div
                class="af-code-line"
                data-stderr={err(i()) ? '' : undefined}
                data-type={kind(i())}
              >
                <span class="af-code-text">{lineText(props, line, i())}</span>
              </div>
            )}
          </For>
        </div>
      </div>
      <Show when={props.tail}>
        <span class="af-code-tail">{props.tail}</span>
      </Show>
    </div>
  );
}

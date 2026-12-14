/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DiffViewer -- Renders unified diff content with Shiki syntax highlighting.
 *
 * Architecture:
 * 1. Diff computation: `diff` library computes structured diffs from old/new text
 * 2. Syntax highlighting: Shiki highlights entire file blocks, split into lines
 * 3. Rendering: Maps diff operations onto highlighted lines with intra-line markers
 *
 * Uses the same Shiki service as CodeBlock for consistent highlighting
 * across markdown code snippets and file diffs.
 */

import {
  For,
  Show,
  createEffect,
  createMemo,
  createSignal,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';
import { useLazyLoad, useLazyLoadBatch } from '../../hooks/useLazyLoad.js';
import { type HighlightRange } from '../../viewmodel/diff-viewer-vm.js';
import { highlightLines, languageFromPath } from '../../lib/syntax-highlighter.js';
import { format, t, tn } from '../../l10n';

// =============================================================================
// Types
// =============================================================================

type DiffLineProps = {
  type: 'context' | 'addition' | 'deletion' | 'hunk';
  content: string;
  /** The larger of the two numbers (sizes the gutter). */
  lineNumber?: number;
  /** The line's number in the old file (context and deletions). */
  oldNumber?: number;
  /** The line's number in the new file (context and additions). */
  newNumber?: number;
  highlightRanges?: HighlightRange[];
  /** Pre-highlighted HTML from Shiki (used instead of content when available) */
  highlightedHtml?: string;
};

type DiffViewerProps = {
  /** The unified diff content to display (mutually exclusive with oldText/newText) */
  content?: string;
  /** Original text content from SessionDiffEvent */
  oldText?: string;
  /** New text content from SessionDiffEvent */
  newText?: string;
  /** File path for language detection (e.g., 'src/auth/token.ts') */
  filePath?: string;
  /** Whether to enable lazy loading for large diffs (default: true) */
  lazyLoad?: boolean;
  /** Number of lines to show initially when lazy loading (default: 50) */
  initialLines?: number;
  /** Number of lines to load in each batch (default: 100) */
  batchSize?: number;
};

// =============================================================================
// Constants
// =============================================================================

const DEFAULT_INITIAL_LINES = 50;
const DEFAULT_BATCH_SIZE = 100;
const LAZY_LOAD_THRESHOLD = 100;

// =============================================================================
// Line styling
// =============================================================================

// RSB-33/34: rows tint with the theme's diff tokens and carry a +/− marker,
// so colour is never the only sign of an added or removed line. Each row is
// painted once, opaque, on the card surface (the tint over it): the gutter
// and the code cell take the row's own fill, so nothing is tinted twice and
// the viewer looks the same in whatever it sits (FileDiff, a story, a card).
const lineClasses = {
  hunk: 'text-muted',
  addition: 'text-primary',
  deletion: 'text-primary',
  context: 'text-secondary',
};

const rowStyles = {
  hunk: { background: 'var(--surface-inset)' },
  context: { background: 'var(--surface-elevated)' },
  addition: {
    background: 'linear-gradient(var(--diff-add-bg), var(--diff-add-bg)), var(--surface-elevated)',
  },
  deletion: {
    background: 'linear-gradient(var(--diff-del-bg), var(--diff-del-bg)), var(--surface-elevated)',
  },
};

const MARKERS = { addition: '+', deletion: '\u2212', context: '', hunk: '' };

/** Git's file preamble (`diff --git`, `index`, `---`/`+++`, modes): the file header already says it. */
const GIT_HEADER =
  /^(diff --git |index |--- |\+\+\+ |new file mode|deleted file mode|old mode|new mode|similarity index|dissimilarity index|rename from|rename to|copy from|copy to)/;

const highlightStyles = {
  addition: { 'background-color': 'var(--diff-add-hl)' },
  deletion: { 'background-color': 'var(--diff-del-hl)' },
};

// =============================================================================
// Diff parsing (unified diff format → structured lines)
// =============================================================================

/**
 * Parse unified diff content into structured lines with intra-line diff info.
 */
function parseDiff(diffContent: string): DiffLineProps[] {
  const rawLines = diffContent.split('\n');
  const result: DiffLineProps[] = [];
  let leftLineNumber = 0;
  let rightLineNumber = 0;
  // Before the first hunk, git's preamble lines are dropped (RSB-31's header shows the path).
  let inHunk = !rawLines.some(l => l.startsWith('@@'));

  let i = 0;
  while (i < rawLines.length) {
    const line = rawLines[i];
    if (line === undefined) {
      i++;
      continue;
    }

    if (!inHunk && GIT_HEADER.test(line)) {
      i++;
      continue;
    }

    if (line.startsWith('@@')) {
      inHunk = true;
      result.push({ type: 'hunk', content: line });
      // Parse line numbers from hunk header
      const match = line.match(/@@ -(\d+)/);
      if (match) leftLineNumber = parseInt(match[1]!, 10) - 1;
      const match2 = line.match(/\+(\d+)/);
      if (match2) rightLineNumber = parseInt(match2[1]!, 10) - 1;
      i++;
      continue;
    }

    if (line.startsWith('-') && !line.startsWith('---')) {
      const nextLine = rawLines[i + 1];
      const hasMatchingAdd =
        nextLine !== undefined && nextLine.startsWith('+') && !nextLine.startsWith('+++');

      if (hasMatchingAdd) {
        const oldContent = line.substring(1);
        const newContent = nextLine.substring(1);
        const [oldRanges, newRanges] = computeIntralineDiff(oldContent, newContent);

        leftLineNumber++;
        result.push({
          type: 'deletion',
          content: oldContent,
          lineNumber: leftLineNumber,
          oldNumber: leftLineNumber,
          ...(oldRanges.length > 0 ? { highlightRanges: oldRanges } : {}),
        });

        rightLineNumber++;
        result.push({
          type: 'addition',
          content: newContent,
          lineNumber: rightLineNumber,
          newNumber: rightLineNumber,
          ...(newRanges.length > 0 ? { highlightRanges: newRanges } : {}),
        });

        i += 2;
        continue;
      } else {
        leftLineNumber++;
        result.push({
          type: 'deletion',
          content: line.substring(1),
          lineNumber: leftLineNumber,
          oldNumber: leftLineNumber,
        });
        i++;
        continue;
      }
    }

    if (line.startsWith('+') && !line.startsWith('+++')) {
      rightLineNumber++;
      result.push({
        type: 'addition',
        content: line.substring(1),
        lineNumber: rightLineNumber,
        newNumber: rightLineNumber,
      });
      i++;
      continue;
    }

    // A blank context line may have lost its leading space; the diff's final newline is not a line.
    const blankContext = line === '' && inHunk && i < rawLines.length - 1;
    if (line.startsWith(' ') || blankContext) {
      leftLineNumber++;
      rightLineNumber++;
      result.push({
        type: 'context',
        content: line.substring(1),
        lineNumber: Math.max(leftLineNumber, rightLineNumber),
        oldNumber: leftLineNumber,
        newNumber: rightLineNumber,
      });
      i++;
      continue;
    }
    if (line === '' && i === rawLines.length - 1) {
      i++;
      continue;
    }

    result.push({ type: 'context', content: line });
    i++;
  }

  return result;
}

/**
 * Compute intra-line diff using longest common prefix/suffix.
 */
function computeIntralineDiff(
  oldLine: string,
  newLine: string,
): [HighlightRange[], HighlightRange[]] {
  let prefixLen = 0;
  const minLen = Math.min(oldLine.length, newLine.length);
  while (prefixLen < minLen && oldLine[prefixLen] === newLine[prefixLen]) prefixLen++;

  if (prefixLen === oldLine.length && prefixLen === newLine.length) return [[], []];

  let suffixLen = 0;
  const maxSuffix = Math.min(oldLine.length - prefixLen, newLine.length - prefixLen);
  while (
    suffixLen < maxSuffix &&
    oldLine[oldLine.length - 1 - suffixLen] === newLine[newLine.length - 1 - suffixLen]
  )
    suffixLen++;

  const oldStart = prefixLen;
  const oldEnd = oldLine.length - suffixLen;
  const newStart = prefixLen;
  const newEnd = newLine.length - suffixLen;

  return [
    oldEnd > oldStart ? [{ start: oldStart, end: oldEnd }] : [],
    newEnd > newStart ? [{ start: newStart, end: newEnd }] : [],
  ];
}

// =============================================================================
// Rendering helpers
// =============================================================================

/**
 * Render line content with optional intra-line diff highlighting.
 * Uses Shiki HTML when available, falls back to escaped plain text.
 */
function renderLineContent(
  content: string,
  highlightRanges: HighlightRange[] | undefined,
  diffType: 'addition' | 'deletion' | 'context' | 'hunk',
  highlightedHtml?: string,
): JSX.Element {
  if (!content && !highlightedHtml) {
    return <span>{'\u00A0'}</span>;
  }

  // For hunks, render plain (the 11 px muted hunk header, RSB-35)
  if (diffType === 'hunk') {
    return <span class="text-[11px]">{content}</span>;
  }

  // If we have Shiki HTML and no intra-line ranges, use it directly
  // The "shiki" class keeps the transparent background app.css gives Shiki output
  if (highlightedHtml && (!highlightRanges || highlightRanges.length === 0)) {
    return (
      <span
        class="shiki"
        style={{ 'white-space': 'pre', 'tab-size': '4' }}
        innerHTML={highlightedHtml}
      />
    );
  }

  // If we have intra-line ranges, render with character-level highlighting
  // (Shiki HTML can't be used here since we need character-level control)
  if (highlightRanges && highlightRanges.length > 0) {
    const segments: { text: string; isHighlighted: boolean }[] = [];
    let lastEnd = 0;

    for (const range of highlightRanges) {
      const start = Math.min(range.start, content.length);
      const end = Math.min(range.end, content.length);
      if (start > lastEnd)
        segments.push({ text: content.slice(lastEnd, start), isHighlighted: false });
      if (end > start) segments.push({ text: content.slice(start, end), isHighlighted: true });
      lastEnd = end;
    }
    if (lastEnd < content.length)
      segments.push({ text: content.slice(lastEnd), isHighlighted: false });

    const hlStyle = diffType === 'addition' ? highlightStyles.addition : highlightStyles.deletion;

    return (
      <span style={{ 'white-space': 'pre', 'tab-size': '4' }}>
        <For each={segments}>
          {segment =>
            segment.isHighlighted ? (
              <span class="rounded px-0.5" style={hlStyle}>
                {segment.text}
              </span>
            ) : (
              <span>{segment.text}</span>
            )
          }
        </For>
      </span>
    );
  }

  // Fallback: Shiki HTML or plain text
  if (highlightedHtml) {
    return (
      <span
        class="shiki"
        style={{ 'white-space': 'pre', 'tab-size': '4' }}
        innerHTML={highlightedHtml}
      />
    );
  }

  return <span style={{ 'white-space': 'pre', 'tab-size': '4' }}>{content}</span>;
}

// =============================================================================
// DiffLine Component
// =============================================================================

/**
 * FST-B-35: `digits` (of the largest line number in the diff) sizes a lean
 * gutter of tabular numbers. RSB-33: 12 px numbers at the muted token
 * (>= 4.5:1), the old and the new number where the diff is >= 480 px wide
 * (one column, the new number or the old one of a deletion, narrower); the
 * gutter stays put while a hunk scrolls sideways; a +/− marker column.
 */
function DiffLine(props: { line: DiffLineProps; digits?: number }): JSX.Element {
  const lineType = () => props.line.type;
  const numberStyle = () => ({ width: `${props.digits ?? 4}ch` });
  const markerClass = () =>
    lineType() === 'addition'
      ? 'text-status-success'
      : lineType() === 'deletion'
        ? 'text-status-error'
        : '';

  return (
    <div
      class="flex"
      classList={{ [lineClasses[lineType()]]: true }}
      style={rowStyles[lineType()]}
      role="row"
      data-diff-line-type={lineType()}
      data-line={props.line.newNumber ?? props.line.oldNumber}
    >
      <div
        class="sticky start-0 z-[1] flex flex-none select-none border-e border-bdr text-end text-[12px] tabular-nums text-muted"
        // Opaque (the row's fill), so code scrolled under it does not show through.
        style={{ background: 'inherit' }}
        data-diff-gutter
        role="cell"
      >
        <span class="box-content hidden px-1.5 @[480px]:block" style={numberStyle()}>
          {props.line.oldNumber ?? ''}
        </span>
        <span class="box-content px-1.5" style={numberStyle()}>
          <span class="@[480px]:hidden">{props.line.newNumber ?? props.line.oldNumber ?? ''}</span>
          <span class="hidden @[480px]:inline">{props.line.newNumber ?? ''}</span>
        </span>
      </div>
      <div
        class={`w-[2ch] flex-none select-none text-center ${markerClass()}`}
        aria-hidden="true"
        data-diff-marker
      >
        {MARKERS[lineType()]}
      </div>
      <div class="flex-1 pe-3" role="cell" data-diff-code>
        {renderLineContent(
          props.line.content,
          props.line.highlightRanges,
          props.line.type,
          props.line.highlightedHtml,
        )}
      </div>
    </div>
  );
}

// =============================================================================
// HunkScroller Component
// =============================================================================

/**
 * RSB-36: a hunk scrolls sideways on its own (the gutter stays, sticky), and
 * a line actually cut at the right edge fades out there (32 px, alpha only),
 * so it reads as "more this way" even where scrollbars are overlays hidden at
 * rest — the activity feed's code blocks' cue. A line that ends before the
 * edge keeps its full row (no fade over its tint). The start edge does not
 * fade: the sticky gutter is there.
 */
function HunkScroller(props: { children: JSX.Element }): JSX.Element {
  let scroller: HTMLDivElement | undefined;
  const [clipped, setClipped] = createSignal(false);
  const measure = () => {
    if (!scroller) return;
    const { scrollLeft, scrollWidth, clientWidth } = scroller;
    const hunkClipped = scrollLeft + clientWidth < scrollWidth - 1;
    setClipped(hunkClipped);
    // The rows whose code runs past the visible edge (read all, then write).
    const rows = Array.from(scroller.querySelectorAll<HTMLElement>('[role="row"]'));
    const edge = scroller.getBoundingClientRect().right;
    const cut = rows.map(row => {
      const code = row.querySelector<HTMLElement>('[data-diff-code] > span');
      return hunkClipped && !!code && code.getBoundingClientRect().right > edge + 0.5;
    });
    const end = scrollLeft + clientWidth;
    const fade = `linear-gradient(to right, black ${end - 32}px, transparent ${end}px)`;
    rows.forEach((row, i) => {
      row.style.maskImage = cut[i] ? fade : '';
      row.style.setProperty('-webkit-mask-image', cut[i] ? fade : '');
    });
  };
  onMount(() => {
    // Absent where nothing lays out (the server, jsdom): measured once.
    if (typeof ResizeObserver === 'undefined') return measure();
    const observer = new ResizeObserver(measure);
    if (scroller) {
      observer.observe(scroller);
      if (scroller.firstElementChild) observer.observe(scroller.firstElementChild);
    }
    onCleanup(() => observer.disconnect());
  });
  return (
    <div
      ref={scroller}
      class="scrollbar-visible overflow-x-auto"
      role="rowgroup"
      data-testid="diff-hunk"
      data-clipped={clipped() ? '' : undefined}
      onScroll={measure}
    >
      <div class="w-max min-w-full">{props.children}</div>
    </div>
  );
}

// =============================================================================
// HunkExpander Component
// =============================================================================

function HunkExpander(): JSX.Element {
  return (
    <div
      class="group flex min-h-6 cursor-pointer items-center gap-2 px-3 text-[11px] text-muted transition-colors hover:bg-surface-hover hover:text-brand"
      title={format(t`Expand to show more context lines`)}
    >
      <div class="flex-1 border-t border-dashed border-bdr group-hover:border-brand/40" />
      <span class="flex items-center gap-1 font-mono">
        <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M19 9l-7 7-7-7"
          />
        </svg>
        {format(t`Show more context`)}
      </span>
      <div class="flex-1 border-t border-dashed border-bdr group-hover:border-brand/40" />
    </div>
  );
}

// =============================================================================
// DiffPlaceholder Component
// =============================================================================

function DiffPlaceholder(props: { lineCount: number }): JSX.Element {
  // The English text does not vary with the count; a translation may.
  const loadingName = () => {
    const count = props.lineCount;
    return format(
      tn('Loading {$count} diff lines...', 'Loading {$count} diff lines...', { count }),
    );
  };
  const moreText = () => {
    const count = props.lineCount - 5;
    return format(tn('{$count} more lines...', '{$count} more lines...', { count }));
  };
  return (
    <div
      class="flex flex-col gap-1 p-4 bg-surface-elevated rounded"
      role="status"
      aria-label={loadingName()}
    >
      <For each={Array.from({ length: Math.min(5, props.lineCount) })}>
        {() => (
          <div
            class="h-5 animate-pulse rounded bg-surface-skeleton"
            style={{ width: `${60 + Math.random() * 30}%` }}
          />
        )}
      </For>
      <Show when={props.lineCount > 5}>
        <div class="text-center text-sm text-muted mt-2">{moreText()}</div>
      </Show>
    </div>
  );
}

// =============================================================================
// Shiki highlighting integration
// =============================================================================

/**
 * Apply Shiki syntax highlighting to parsed diff lines.
 *
 * Reconstructs the full file content from diff lines (using new-side for
 * additions/context, old-side for deletions), highlights the full block
 * with Shiki, then maps highlighted lines back onto the diff structure.
 */
async function highlightDiffLines(
  lines: DiffLineProps[],
  filePath?: string,
): Promise<DiffLineProps[]> {
  const lang = filePath ? languageFromPath(filePath) : undefined;
  if (!lang) return lines;

  // Collect all code lines in order (for highlighting as a block)
  const codeLines: string[] = [];
  const lineMapping: Array<{ index: number; codeLineIndex: number }> = [];

  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!;
    if (line.type === 'hunk') continue;
    lineMapping.push({ index: i, codeLineIndex: codeLines.length });
    codeLines.push(line.content || '');
  }

  if (codeLines.length === 0) return lines;

  const highlighted = await highlightLines(codeLines.join('\n'), lang);

  // Map highlighted HTML back onto diff lines
  const result = lines.map(line => ({ ...line }));
  for (const { index, codeLineIndex } of lineMapping) {
    const html = highlighted[codeLineIndex];
    if (html) {
      result[index] = { ...result[index]!, highlightedHtml: html };
    }
  }

  return result;
}

// =============================================================================
// Main DiffViewer Component
// =============================================================================

export const DiffViewer = (props: DiffViewerProps) => {
  // Parse diff lines from content or compute from old/new text
  const rawLines = createMemo((): DiffLineProps[] => {
    if (props.content) return parseDiff(props.content);
    // oldText/newText mode would use the diff library here
    // For now, fall back to empty (the VM handles this mode)
    return [];
  });

  const [highlightedLines, setHighlightedLines] = createSignal<DiffLineProps[] | undefined>();
  let highlightRequestSeq = 0;

  // Apply Shiki highlighting asynchronously without participating in Suspense.
  // Raw diff lines must remain visible while highlighter assets load.
  createEffect(() => {
    const lines = rawLines();
    const filePath = props.filePath;
    const requestSeq = ++highlightRequestSeq;
    setHighlightedLines(undefined);

    void highlightDiffLines(lines, filePath)
      .then(nextLines => {
        if (requestSeq === highlightRequestSeq) {
          setHighlightedLines(nextLines);
        }
      })
      .catch(() => {
        if (requestSeq === highlightRequestSeq) {
          setHighlightedLines(lines);
        }
      });
  });

  // Use highlighted lines when ready, raw lines as fallback.
  const displayLines = () => highlightedLines() ?? rawLines();

  const totalLineCount = createMemo(() => displayLines().length);
  /** FST-B-35: the gutter is as wide as the largest line number of the whole diff. */
  const gutterDigits = createMemo(
    () => String(rawLines().reduce((max, line) => Math.max(max, line.lineNumber ?? 0), 1)).length,
  );

  const shouldLazyLoad = createMemo(() => {
    if (props.lazyLoad === false) return false;
    return totalLineCount() > LAZY_LOAD_THRESHOLD;
  });

  const initialLines = () => props.initialLines ?? DEFAULT_INITIAL_LINES;
  const batchSize = () => props.batchSize ?? DEFAULT_BATCH_SIZE;

  const { visibleCount, hasMore, setSentinelRef, loadMore } = useLazyLoadBatch(totalLineCount, {
    initialBatch: initialLines(),
    batchSize: batchSize(),
    rootMargin: '200px 0px',
  });

  const linesToRender = createMemo(() => {
    const lines = displayLines();
    if (!shouldLazyLoad()) return lines;
    return lines.slice(0, visibleCount());
  });

  const remainingLines = createMemo(() => totalLineCount() - visibleCount());

  // The lazy-load texts. Their English does not vary with the count; a
  // translation may. The button's accessible name is two whole sentences.
  const loadMoreName = () => {
    const count = Math.min(batchSize(), remainingLines());
    const remaining = remainingLines();
    const load = format(tn('Load {$count} more lines.', 'Load {$count} more lines.', { count }));
    const left = format(
      tn('{$remaining} lines remaining.', '{$remaining} lines remaining.', { remaining }),
    );
    return `${load} ${left}`;
  };
  const loadMoreText = () => {
    const remaining = remainingLines();
    return format(
      tn('Load more ({$remaining} lines remaining)', 'Load more ({$remaining} lines remaining)', {
        remaining,
      }),
    );
  };
  const allLoadedText = () => {
    const count = totalLineCount();
    return format(tn('All {$count} lines loaded', 'All {$count} lines loaded', { count }));
  };

  // The lines in hunks (a hunk header starts one). Each hunk scrolls sideways
  // on its own, so a long line is read by scrolling its hunk, not clipped.
  const hunks = createMemo(() => {
    const groups: DiffLineProps[][] = [];
    for (const line of linesToRender()) {
      if (line.type === 'hunk' || groups.length === 0) groups.push([]);
      groups[groups.length - 1]!.push(line);
    }
    return groups;
  });

  return (
    <div
      // FST-B-46: the content code size (12.5 px), as the feed's output and code blocks.
      // A container: the gutter shows both line numbers from 480 px (RSB-33).
      class="@container font-mono text-(length:--content-code-size) leading-(--content-code-line)"
      role="table"
      aria-label={format(t`Diff content`)}
      // A diff reads left to right in every locale.
      dir="ltr"
      aria-rowcount={totalLineCount()}
    >
      <For each={hunks()}>
        {(hunk, index) => (
          <>
            <Show when={hunk[0]?.type === 'hunk' && index() > 0}>
              <HunkExpander />
            </Show>
            <HunkScroller>
              <For each={hunk}>{line => <DiffLine line={line} digits={gutterDigits()} />}</For>
            </HunkScroller>
          </>
        )}
      </For>

      <Show when={shouldLazyLoad() && hasMore()}>
        <div
          ref={setSentinelRef}
          class="flex items-center justify-center p-4 bg-surface-elevated border-t border-bdr"
        >
          <button onClick={loadMore} class="btn btn-secondary btn-sm" aria-label={loadMoreName()}>
            {loadMoreText()}
          </button>
        </div>
      </Show>

      <Show when={shouldLazyLoad() && !hasMore()}>
        <div
          class="flex items-center justify-center p-2 text-sm text-muted bg-surface-elevated border-t border-bdr"
          role="status"
        >
          {allLoadedText()}
        </div>
      </Show>
    </div>
  );
};

// =============================================================================
// LazyDiffViewer Component
// =============================================================================

type LazyDiffViewerProps = {
  content: string;
  filePath?: string;
  estimatedHeight?: number;
};

export const LazyDiffViewer = (props: LazyDiffViewerProps): JSX.Element => {
  const { shouldLoad, setRef } = useLazyLoad({
    rootMargin: '200px 0px',
    threshold: 0.1,
    loadOnce: true,
  });

  const estimatedHeight = () => props.estimatedHeight ?? 200;
  const estimatedLineCount = createMemo(() => props.content.split('\n').length);

  return (
    <div ref={setRef} style={{ 'min-height': shouldLoad() ? undefined : `${estimatedHeight()}px` }}>
      <Show when={shouldLoad()} fallback={<DiffPlaceholder lineCount={estimatedLineCount()} />}>
        <DiffViewer
          content={props.content}
          {...(props.filePath ? { filePath: props.filePath } : {})}
        />
      </Show>
    </div>
  );
};

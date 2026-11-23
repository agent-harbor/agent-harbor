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

import { For, Show, createEffect, createMemo, createSignal, type JSX } from 'solid-js';
import { useLazyLoad, useLazyLoadBatch } from '../../hooks/useLazyLoad.js';
import { useReducedMotion } from '../../hooks/useAccessibility.js';
import { type HighlightRange } from '../../viewmodel/diff-viewer-vm.js';
import { highlightLines, languageFromPath } from '../../lib/syntax-highlighter.js';

// =============================================================================
// Types
// =============================================================================

type DiffLineProps = {
  type: 'context' | 'addition' | 'deletion' | 'hunk';
  content: string;
  lineNumber?: number;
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

const lineClasses = {
  hunk: 'bg-white/[0.02] text-muted/50 px-2 py-1 text-xs border-l-4 border-blue-500/30',
  addition: 'text-green-300 border-l-4 border-green-400',
  deletion: 'text-red-300 border-l-4 border-red-400',
  context: 'bg-surface-overlay text-secondary border-l-4 border-transparent',
};

const lineStyles = {
  addition: { 'background-color': 'var(--diff-add-bg)' },
  deletion: { 'background-color': 'var(--diff-del-bg)' },
};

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

  let i = 0;
  while (i < rawLines.length) {
    const line = rawLines[i];
    if (line === undefined) {
      i++;
      continue;
    }

    if (line.startsWith('@@')) {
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
          ...(oldRanges.length > 0 ? { highlightRanges: oldRanges } : {}),
        });

        rightLineNumber++;
        result.push({
          type: 'addition',
          content: newContent,
          lineNumber: rightLineNumber,
          ...(newRanges.length > 0 ? { highlightRanges: newRanges } : {}),
        });

        i += 2;
        continue;
      } else {
        leftLineNumber++;
        result.push({ type: 'deletion', content: line.substring(1), lineNumber: leftLineNumber });
        i++;
        continue;
      }
    }

    if (line.startsWith('+') && !line.startsWith('+++')) {
      rightLineNumber++;
      result.push({ type: 'addition', content: line.substring(1), lineNumber: rightLineNumber });
      i++;
      continue;
    }

    if (line.startsWith(' ')) {
      leftLineNumber++;
      rightLineNumber++;
      result.push({ type: 'context', content: line.substring(1), lineNumber: rightLineNumber });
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

  // For hunks, render plain
  if (diffType === 'hunk') {
    return <span class="font-bold">{content}</span>;
  }

  // If we have Shiki HTML and no intra-line ranges, use it directly
  // The "shiki" class is needed so the CSS rule `:root .shiki span { color: var(--shiki-dark) }` applies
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
 * gutter — tabular numbers, a hairline edge instead of padding. Without it
 * the gutter keeps its former 48 px width.
 */
function DiffLine(props: { line: DiffLineProps; digits?: number }): JSX.Element {
  const lineType = () => props.line.type;
  const lineStyle = () => {
    const type = lineType();
    if (type === 'addition' || type === 'deletion') return lineStyles[type];
    return undefined;
  };

  return (
    <div
      class="flex"
      classList={{ [lineClasses[lineType()]]: true }}
      style={lineStyle()}
      role="row"
      data-diff-line-type={lineType()}
    >
      <div
        class={
          props.digits
            ? 'flex-none box-content px-1 text-right tabular-nums text-muted text-[11px] select-none border-r border-bdr'
            : 'w-12 pr-2 text-right text-white/[0.25] text-[12px] select-none'
        }
        style={props.digits ? { width: `${props.digits}ch` } : undefined}
        data-diff-gutter
        role="cell"
      >
        {props.line.lineNumber ?? ''}
      </div>
      <div class={props.digits ? 'flex-1 pl-1.5' : 'flex-1 pl-2'} role="cell">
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
// HunkExpander Component
// =============================================================================

function HunkExpander(): JSX.Element {
  return (
    <div
      class="flex items-center gap-2 px-3 py-1 text-[10px] text-muted hover:text-brand-primary hover:bg-cyan-400/5 cursor-pointer transition-colors group"
      title="Expand to show more context lines"
    >
      <div class="flex-1 border-t border-dashed border-bdr group-hover:border-cyan-400/30" />
      <span class="flex items-center gap-1 font-mono">
        <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M19 9l-7 7-7-7"
          />
        </svg>
        Show more context
      </span>
      <div class="flex-1 border-t border-dashed border-bdr group-hover:border-cyan-400/30" />
    </div>
  );
}

// =============================================================================
// DiffPlaceholder Component
// =============================================================================

function DiffPlaceholder(props: { lineCount: number }): JSX.Element {
  const { prefersReducedMotion } = useReducedMotion();

  return (
    <div
      class="flex flex-col gap-1 p-4 bg-surface-overlay rounded"
      role="status"
      aria-label={`Loading ${props.lineCount} diff lines...`}
    >
      <For each={Array.from({ length: Math.min(5, props.lineCount) })}>
        {() => (
          <div
            class={`h-5 bg-default rounded ${prefersReducedMotion() ? '' : 'animate-pulse'}`}
            style={{ width: `${60 + Math.random() * 30}%` }}
          />
        )}
      </For>
      <Show when={props.lineCount > 5}>
        <div class="text-center text-sm text-muted mt-2">{props.lineCount - 5} more lines...</div>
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
      class="font-mono text-(length:--content-code-size) leading-(--content-code-line)"
      role="table"
      aria-label="Diff content"
      aria-rowcount={totalLineCount()}
    >
      <For each={hunks()}>
        {(hunk, index) => (
          <>
            <Show when={hunk[0]?.type === 'hunk' && index() > 0}>
              <HunkExpander />
            </Show>
            <div class="overflow-x-auto" role="rowgroup" data-testid="diff-hunk">
              <div class="w-max min-w-full">
                <For each={hunk}>{line => <DiffLine line={line} digits={gutterDigits()} />}</For>
              </div>
            </div>
          </>
        )}
      </For>

      <Show when={shouldLazyLoad() && hasMore()}>
        <div
          ref={setSentinelRef}
          class="flex items-center justify-center p-4 bg-surface-overlay border-t border-bdr"
        >
          <button
            onClick={loadMore}
            class="px-4 py-2 text-sm font-medium bg-surface-hover hover:bg-surface-hover text-primary rounded transition-colors duration-200 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400"
            aria-label={`Load ${Math.min(batchSize(), remainingLines())} more lines. ${remainingLines()} lines remaining.`}
          >
            Load more ({remainingLines()} lines remaining)
          </button>
        </div>
      </Show>

      <Show when={shouldLazyLoad() && !hasMore()}>
        <div
          class="flex items-center justify-center p-2 text-sm text-muted bg-surface-overlay border-t border-bdr"
          role="status"
        >
          All {totalLineCount()} lines loaded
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

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DiffViewer -- Renders unified diff content with syntax highlighting.
 *
 * **M13 Implementation**: Added lazy loading support for performance.
 *
 * **Features**:
 * - Syntax highlighting for Rust code
 * - Intra-line diff highlighting
 * - Lazy loading of large diff sections
 * - Reduced motion support
 *
 * **Accessibility**:
 * - Semantic markup for diff lines
 * - Screen reader friendly line numbers
 * - Keyboard navigable content
 */

import { For, JSX, Show, createMemo } from 'solid-js';
import { useLazyLoad, useLazyLoadBatch } from '~/hooks/useLazyLoad';
import { useReducedMotion } from '~/hooks/useAccessibility';

const highlightSyntax = (code: string) => {
  if (!code || code.trim() === '') {
    return <span>{code || '\u00A0'}</span>;
  }

  const keywords = [
    'fn',
    'let',
    'mut',
    'if',
    'else',
    'for',
    'while',
    'loop',
    'match',
    'return',
    'struct',
    'enum',
    'impl',
    'trait',
    'use',
    'mod',
    'pub',
    'crate',
    'super',
    'Self',
    'self',
    'true',
    'false',
    'Some',
    'None',
    'Ok',
    'Err',
    'Result',
    'Box',
    'Vec',
    'HashMap',
    'String',
    'println',
    'eprintln',
    'format',
    'std',
    'collections',
    'io',
    'error',
    'process',
    'env',
    'args',
    'collect',
    'exit',
    'path',
    'Path',
    'exists',
    'fs',
    'read_to_string',
    'dyn',
    'Error',
    'into',
    'as',
    'ref',
  ];

  const types = ['i32', 'u32', 'i64', 'u64', 'usize', 'isize', 'f32', 'f64', 'bool', 'char'];

  const tokens = code
    .split(/(\s+|[{}();,.=<>!+\-*/&|?:[\]]|\w+|"[^"]*"|'[^']*'|\/\/.*)/g)
    .filter(token => token !== undefined && token !== '');

  return (
    <span style={{ 'white-space': 'pre', 'tab-size': '4' }}>
      <For each={tokens}>
        {(token: string) => {
          if (keywords.includes(token)) {
            return <span class="font-medium text-purple-600">{token}</span>;
          }
          if (types.includes(token)) {
            return <span class="font-medium text-orange-600">{token}</span>;
          }
          if (token.startsWith('"') && token.endsWith('"')) {
            return <span class="text-green-600">{token}</span>;
          }
          if (token.startsWith("'") && token.endsWith("'")) {
            return <span class="text-green-600">{token}</span>;
          }
          if (token.startsWith('//')) {
            return <span class="text-gray-500 italic">{token}</span>;
          }
          if (/^[{}();,.=<>!+\-*/&|?:[\]]+$/.test(token)) {
            return <span class="text-blue-500">{token}</span>;
          }
          return <span>{token}</span>;
        }}
      </For>
    </span>
  );
};

/**
 * Represents a range of characters to highlight within a line.
 * Uses byte offsets for consistency with the Rust implementation.
 */
type HighlightRange = {
  start: number;
  end: number;
};

/**
 * Compute intra-line diff between two strings.
 *
 * Returns highlight ranges for both old and new strings indicating which
 * character positions differ. Uses a simple longest common prefix/suffix
 * algorithm to find changed portions.
 *
 * Algorithm:
 * 1. Find the longest common prefix
 * 2. Find the longest common suffix (after the prefix)
 * 3. Everything in the middle is considered changed
 *
 * @param oldLine - The original line content (without the leading '-')
 * @param newLine - The new line content (without the leading '+')
 * @returns Tuple of [oldRanges, newRanges] with highlight ranges
 */
const computeIntralineDiff = (
  oldLine: string,
  newLine: string
): [HighlightRange[], HighlightRange[]] => {
  // Find common prefix length
  let prefixLen = 0;
  const minLen = Math.min(oldLine.length, newLine.length);
  while (prefixLen < minLen && oldLine[prefixLen] === newLine[prefixLen]) {
    prefixLen++;
  }

  // If strings are identical
  if (prefixLen === oldLine.length && prefixLen === newLine.length) {
    return [[], []];
  }

  // Find common suffix length (starting after the prefix)
  let suffixLen = 0;
  const oldRemaining = oldLine.length - prefixLen;
  const newRemaining = newLine.length - prefixLen;
  const maxSuffix = Math.min(oldRemaining, newRemaining);

  while (
    suffixLen < maxSuffix &&
    oldLine[oldLine.length - 1 - suffixLen] === newLine[newLine.length - 1 - suffixLen]
  ) {
    suffixLen++;
  }

  // Calculate change ranges
  const oldChangeStart = prefixLen;
  const oldChangeEnd = oldLine.length - suffixLen;
  const newChangeStart = prefixLen;
  const newChangeEnd = newLine.length - suffixLen;

  const oldRanges: HighlightRange[] =
    oldChangeEnd > oldChangeStart ? [{ start: oldChangeStart, end: oldChangeEnd }] : [];

  const newRanges: HighlightRange[] =
    newChangeEnd > newChangeStart ? [{ start: newChangeStart, end: newChangeEnd }] : [];

  return [oldRanges, newRanges];
};

type DiffLineProps = {
  type: 'context' | 'addition' | 'deletion' | 'hunk';
  content: string;
  lineNumber?: number;
  /** Highlight ranges for intra-line diff (byte offsets within content) */
  highlightRanges?: HighlightRange[];
};

/**
 * Parse diff content into structured lines with intra-line diff information.
 *
 * Detects paired deletion/addition lines and computes character-level
 * differences for highlighting.
 */
const parseDiff = (diffContent: string): DiffLineProps[] => {
  const rawLines = diffContent.split('\n');
  const result: DiffLineProps[] = [];
  let leftLineNumber = 0;
  let rightLineNumber = 0;

  let i = 0;
  while (i < rawLines.length) {
    const line = rawLines[i];
    // Guard against undefined line (should not happen, but TypeScript requires it)
    if (line === undefined) {
      i++;
      continue;
    }

    if (line.startsWith('@@')) {
      result.push({ type: 'hunk', content: line });
      i++;
      continue;
    }

    // Check for paired deletion/addition (change pair)
    if (line.startsWith('-') && !line.startsWith('---')) {
      const nextLine = rawLines[i + 1];
      const hasMatchingAdd =
        nextLine !== undefined && nextLine.startsWith('+') && !nextLine.startsWith('+++');

      if (hasMatchingAdd) {
        // This is a change pair - compute intra-line diff
        const oldContent = line.substring(1);
        const newContent = nextLine.substring(1);
        const [oldRanges, newRanges] = computeIntralineDiff(oldContent, newContent);

        leftLineNumber++;
        result.push({
          type: 'deletion',
          content: oldContent,
          lineNumber: leftLineNumber,
          highlightRanges: oldRanges,
        });

        rightLineNumber++;
        result.push({
          type: 'addition',
          content: newContent,
          lineNumber: rightLineNumber,
          highlightRanges: newRanges,
        });

        i += 2;
        continue;
      } else {
        // Standalone deletion
        leftLineNumber++;
        result.push({ type: 'deletion', content: line.substring(1), lineNumber: leftLineNumber });
        i++;
        continue;
      }
    }

    if (line.startsWith('+') && !line.startsWith('+++')) {
      // Standalone addition (not part of a pair)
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

    // Other lines (e.g., ---, +++, or unrecognized)
    result.push({ type: 'context', content: line });
    i++;
  }

  return result;
};

/**
 * Render content with intra-line highlighting.
 *
 * Applies a brighter background color to the changed portions of the line.
 */
const renderContentWithHighlights = (
  content: string,
  highlightRanges: HighlightRange[] | undefined,
  highlightClass: string
): JSX.Element => {
  if (!content || content.trim() === '') {
    return <span>{content || '\u00A0'}</span>;
  }

  if (!highlightRanges || highlightRanges.length === 0) {
    return highlightSyntax(content);
  }

  // Build segments with highlight information
  const segments: { text: string; isHighlighted: boolean }[] = [];
  let lastEnd = 0;

  for (const range of highlightRanges) {
    const start = Math.min(range.start, content.length);
    const end = Math.min(range.end, content.length);

    if (start > lastEnd) {
      // Add unhighlighted portion
      segments.push({ text: content.slice(lastEnd, start), isHighlighted: false });
    }

    if (end > start) {
      // Add highlighted portion
      segments.push({ text: content.slice(start, end), isHighlighted: true });
    }

    lastEnd = end;
  }

  // Add remaining unhighlighted content
  if (lastEnd < content.length) {
    segments.push({ text: content.slice(lastEnd), isHighlighted: false });
  }

  return (
    <span style={{ 'white-space': 'pre', 'tab-size': '4' }}>
      <For each={segments}>
        {segment =>
          segment.isHighlighted ? (
            <span class={highlightClass}>{segment.text}</span>
          ) : (
            <span>{segment.text}</span>
          )
        }
      </For>
    </span>
  );
};

// =============================================================================
// Types
// =============================================================================

type DiffViewerProps = {
  /** The unified diff content to display */
  content: string;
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

/** Default number of lines to show initially */
const DEFAULT_INITIAL_LINES = 50;

/** Default batch size for lazy loading */
const DEFAULT_BATCH_SIZE = 100;

/** Threshold for enabling lazy loading (line count) */
const LAZY_LOAD_THRESHOLD = 100;

// =============================================================================
// Base line and highlight classes
// =============================================================================

// Base line classes with background colors matching the TUI theme
// Background colors: green bg rgb(25, 50, 35), red bg rgb(60, 25, 35)
const lineClasses = {
  hunk: 'bg-gray-100 text-gray-700 px-2 py-1 text-xs border-l-4 border-blue-400',
  addition: 'bg-green-50 text-green-800 border-l-4 border-green-400',
  deletion: 'bg-red-50 text-red-800 border-l-4 border-red-400',
  context: 'bg-gray-50 text-gray-700 border-l-4 border-gray-300',
};

// Highlight classes for intra-line changes (brighter backgrounds)
// Highlight colors: green hl rgb(40, 80, 55), red hl rgb(100, 40, 55)
const highlightClasses = {
  addition: 'bg-green-200 rounded px-0.5',
  deletion: 'bg-red-200 rounded px-0.5',
};

// =============================================================================
// DiffLine Component
// =============================================================================

/**
 * Renders a single diff line with proper styling and accessibility.
 */
function DiffLine(props: { line: DiffLineProps }): JSX.Element {
  const lineType = () => props.line.type;
  const lineContent = () => props.line.content;
  const lineNumber = () => props.line.lineNumber;
  const ranges = () => props.line.highlightRanges;

  // Generate accessible label for the line
  const ariaLabel = () => {
    const type = lineType();
    const num = lineNumber();
    const numStr = num ? `Line ${num}: ` : '';

    switch (type) {
      case 'addition':
        return `${numStr}Added: ${lineContent()}`;
      case 'deletion':
        return `${numStr}Removed: ${lineContent()}`;
      case 'hunk':
        return `Hunk header: ${lineContent()}`;
      default:
        return `${numStr}${lineContent()}`;
    }
  };

  return (
    <div
      class="flex"
      classList={{ [lineClasses[lineType()]]: true }}
      role="row"
      aria-label={ariaLabel()}
    >
      <div
        class="w-12 pr-2 text-right text-gray-500 select-none"
        role="cell"
        aria-label={lineNumber() ? `Line ${lineNumber()}` : undefined}
      >
        {lineNumber() ?? ''}
      </div>
      <div class="flex-1 pl-2" role="cell">
        {lineType() === 'hunk' ? (
          <span class="font-bold">{lineContent()}</span>
        ) : lineType() === 'addition' || lineType() === 'deletion' ? (
          renderContentWithHighlights(
            lineContent() || '\u00A0',
            ranges(),
            highlightClasses[lineType() as 'addition' | 'deletion'],
          )
        ) : (
          highlightSyntax(lineContent() || '\u00A0')
        )}
      </div>
    </div>
  );
}

// =============================================================================
// DiffPlaceholder Component
// =============================================================================

/**
 * Placeholder shown while diff content is loading.
 */
function DiffPlaceholder(props: { lineCount: number }): JSX.Element {
  const { prefersReducedMotion } = useReducedMotion();

  return (
    <div
      class="flex flex-col gap-1 p-4 bg-gray-50 rounded"
      role="status"
      aria-label={`Loading ${props.lineCount} diff lines...`}
    >
      <For each={Array.from({ length: Math.min(5, props.lineCount) })}>
        {() => (
          <div
            class={`h-5 bg-gray-200 rounded ${prefersReducedMotion() ? '' : 'animate-pulse'}`}
            style={{ width: `${60 + Math.random() * 30}%` }}
          />
        )}
      </For>
      <Show when={props.lineCount > 5}>
        <div class="text-center text-sm text-gray-500 mt-2">
          {props.lineCount - 5} more lines...
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Main DiffViewer Component
// =============================================================================

/**
 * DiffViewer component with lazy loading support for large diffs.
 *
 * **Features**:
 * - Syntax highlighting for code
 * - Intra-line diff highlighting
 * - Progressive loading for large diffs
 * - Accessibility support with ARIA labels
 *
 * **Performance**:
 * - Diffs with more than 100 lines are loaded progressively
 * - Initial batch loads immediately, subsequent batches on scroll
 * - Reduces initial render time for large diffs
 */
export const DiffViewer = (props: DiffViewerProps) => {
  const allLines = createMemo(() => parseDiff(props.content));
  const totalLineCount = createMemo(() => allLines().length);

  // Determine if lazy loading should be enabled
  const shouldLazyLoad = createMemo(() => {
    if (props.lazyLoad === false) return false;
    return totalLineCount() > LAZY_LOAD_THRESHOLD;
  });

  const initialLines = () => props.initialLines ?? DEFAULT_INITIAL_LINES;
  const batchSize = () => props.batchSize ?? DEFAULT_BATCH_SIZE;

  // Batch lazy loading for large diffs
  const { visibleCount, hasMore, setSentinelRef, loadMore } = useLazyLoadBatch(
    totalLineCount,
    {
      initialBatch: initialLines(),
      batchSize: batchSize(),
      rootMargin: '200px 0px',
    },
  );

  // Get lines to render based on lazy loading state
  const linesToRender = createMemo(() => {
    const lines = allLines();
    if (!shouldLazyLoad()) {
      return lines;
    }
    return lines.slice(0, visibleCount());
  });

  // Calculate remaining lines for the load more button
  const remainingLines = createMemo(() => {
    return totalLineCount() - visibleCount();
  });

  return (
    <div
      class="font-mono text-sm leading-relaxed"
      role="table"
      aria-label="Diff content"
      aria-rowcount={totalLineCount()}
    >
      <For each={linesToRender()}>
        {(line) => <DiffLine line={line} />}
      </For>

      {/* Sentinel and load more section for lazy loading */}
      <Show when={shouldLazyLoad() && hasMore()}>
        <div
          ref={setSentinelRef}
          class="flex items-center justify-center p-4 bg-gray-50 border-t border-gray-200"
        >
          <button
            onClick={loadMore}
            class={`
              px-4 py-2 text-sm font-medium
              bg-gray-100 hover:bg-gray-200
              text-gray-700 rounded
              transition-colors duration-200
              focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
            `}
            aria-label={`Load ${Math.min(batchSize(), remainingLines())} more lines. ${remainingLines()} lines remaining.`}
          >
            Load more ({remainingLines()} lines remaining)
          </button>
        </div>
      </Show>

      {/* Completion indicator */}
      <Show when={shouldLazyLoad() && !hasMore()}>
        <div
          class="flex items-center justify-center p-2 text-sm text-gray-500 bg-gray-50 border-t border-gray-200"
          role="status"
          aria-label="All diff lines loaded"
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

/**
 * Props for the LazyDiffViewer wrapper component.
 */
type LazyDiffViewerProps = {
  /** The unified diff content to display */
  content: string;
  /** Estimated height of the diff section for placeholder sizing */
  estimatedHeight?: number;
};

/**
 * Wrapper component that defers rendering of DiffViewer until visible.
 *
 * Use this when the DiffViewer is in a scrollable container and may not
 * be immediately visible. The content will only be parsed and rendered
 * when the user scrolls it into view.
 *
 * **Usage**:
 * ```tsx
 * <LazyDiffViewer
 *   content={diffContent}
 *   estimatedHeight={500}
 * />
 * ```
 */
export const LazyDiffViewer = (props: LazyDiffViewerProps): JSX.Element => {
  const { shouldLoad, setRef } = useLazyLoad({
    rootMargin: '200px 0px',
    threshold: 0.1,
    loadOnce: true,
  });

  const estimatedHeight = () => props.estimatedHeight ?? 200;

  // Estimate line count from content for placeholder
  const estimatedLineCount = createMemo(() => {
    return props.content.split('\n').length;
  });

  return (
    <div
      ref={setRef}
      style={{ 'min-height': shouldLoad() ? undefined : `${estimatedHeight()}px` }}
    >
      <Show
        when={shouldLoad()}
        fallback={<DiffPlaceholder lineCount={estimatedLineCount()} />}
      >
        <DiffViewer content={props.content} />
      </Show>
    </div>
  );
};

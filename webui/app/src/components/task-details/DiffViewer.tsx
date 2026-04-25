/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DiffViewer -- Renders unified diff content with syntax highlighting.
 *
 * **M4 Implementation**: Added intra-line highlighting and SessionDiffEvent support.
 * **M13 Implementation**: Added lazy loading support for performance.
 *
 * **Features**:
 * - Syntax highlighting for Rust code
 * - Intra-line diff highlighting for character-level changes
 * - Line-level coloring (added=green bg #193223, removed=red bg #3c1923)
 * - Intra-line highlighting (added=#285038, removed=#64283a)
 * - Hunk headers with proper "@@ -old,count +new,count @@" format
 * - Lazy loading of large diff sections
 * - Reduced motion support
 * - Support for SessionDiffEvent (old_text/new_text) payloads
 *
 * **Accessibility**:
 * - Semantic markup for diff lines
 * - Screen reader friendly line numbers
 * - Keyboard navigable content
 */

import { For, JSX, Show, createMemo } from 'solid-js';
import { useLazyLoad, useLazyLoadBatch } from '~/hooks/useLazyLoad';
import { useReducedMotion } from '~/hooks/useAccessibility';
import { DiffViewerVM, type HighlightRange } from '~/viewmodel/diff-viewer-vm';

// TODO: Replace this custom Rust-only tokenizer with Shiki for language-agnostic
// syntax highlighting. Per-line highlighting with Shiki requires either highlighting
// full blocks and splitting by newline, or batching single-line highlight calls.
// See ~/lib/syntax-highlighter.ts for the Shiki service.
const highlightSyntax = (code: string) => {
  if (!code || code.trim() === '') {
    return <span>{code || '\u00A0'}</span>;
  }

  const keywords = [
    // Shared
    'if',
    'else',
    'for',
    'while',
    'return',
    'true',
    'false',
    'as',
    'new',
    'this',
    'throw',
    'try',
    'catch',
    'finally',
    'typeof',
    'instanceof',
    'in',
    'of',
    'delete',
    // Rust
    'fn',
    'let',
    'mut',
    'loop',
    'match',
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
    'Some',
    'None',
    'Ok',
    'Err',
    'dyn',
    'ref',
    'move',
    'where',
    'async',
    'await',
    // TypeScript / JavaScript
    'const',
    'var',
    'function',
    'class',
    'interface',
    'type',
    'export',
    'import',
    'from',
    'default',
    'extends',
    'implements',
    'static',
    'get',
    'set',
    'switch',
    'case',
    'break',
    'continue',
    'do',
    'void',
    'null',
    'undefined',
    'yield',
    'debugger',
    'with',
    'abstract',
    'declare',
    'readonly',
    'keyof',
    'namespace',
    'module',
    'require',
    'satisfies',
    // Python
    'def',
    'class',
    'import',
    'from',
    'pass',
    'raise',
    'with',
    'yield',
    'lambda',
    'nonlocal',
    'global',
    'assert',
    'elif',
    'except',
    'not',
    'and',
    'or',
    'is',
    // Go
    'func',
    'package',
    'defer',
    'go',
    'chan',
    'select',
    'range',
    'map',
    'make',
  ];

  const types = [
    // Rust
    'i32',
    'u32',
    'i64',
    'u64',
    'usize',
    'isize',
    'f32',
    'f64',
    'bool',
    'char',
    'Result',
    'Box',
    'Vec',
    'HashMap',
    'String',
    'Option',
    'Error',
    // TypeScript
    'string',
    'number',
    'boolean',
    'any',
    'never',
    'unknown',
    'object',
    'symbol',
    'Array',
    'Map',
    'Set',
    'Promise',
    'Record',
    'Partial',
    'Required',
    'Readonly',
    // Python
    'int',
    'float',
    'str',
    'list',
    'dict',
    'tuple',
    'set',
    'bytes',
    'None',
  ];

  const tokens = code
    .split(/(\s+|[{}();,.=<>!+\-*/&|?:[\]]|\w+|"[^"]*"|'[^']*'|\/\/.*)/g)
    .filter(token => token !== undefined && token !== '');

  return (
    <span style={{ 'white-space': 'pre', 'tab-size': '4' }}>
      <For each={tokens}>
        {(token: string) => {
          if (keywords.includes(token)) {
            return <span class="font-medium text-purple-400">{token}</span>;
          }
          if (types.includes(token)) {
            return <span class="font-medium text-amber-400">{token}</span>;
          }
          if (token.startsWith('"') && token.endsWith('"')) {
            return <span class="text-green-400">{token}</span>;
          }
          if (token.startsWith("'") && token.endsWith("'")) {
            return <span class="text-green-400">{token}</span>;
          }
          if (token.startsWith('//') || token.startsWith('#')) {
            return <span class="text-gray-500 italic">{token}</span>;
          }
          if (/^[{}();,.=<>!+\-*/&|?:[\]]+$/.test(token)) {
            return <span class="text-gray-400">{token}</span>;
          }
          return <span>{token}</span>;
        }}
      </For>
    </span>
  );
};

// HighlightRange type is imported from the viewmodel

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
  newLine: string,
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
 * Uses inline styles for precise color control per M4 spec.
 */
const renderContentWithHighlights = (
  content: string,
  highlightRanges: HighlightRange[] | undefined,
  highlightClass: string,
  highlightStyle: Record<string, string>,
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
            <span class={highlightClass} style={highlightStyle}>
              {segment.text}
            </span>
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

/**
 * Props for DiffViewer component.
 *
 * Supports two input modes:
 * 1. Unified diff content (content prop)
 * 2. SessionDiffEvent format (oldText/newText props)
 *
 * When oldText and newText are provided, the component will compute
 * the diff automatically with intra-line highlighting.
 */
type DiffViewerProps = {
  /** The unified diff content to display (mutually exclusive with oldText/newText) */
  content?: string;
  /** Original text content from SessionDiffEvent */
  oldText?: string;
  /** New text content from SessionDiffEvent */
  newText?: string;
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

/**
 * Line background colors matching the Agent Harbor dark theme palette.
 *
 * M4 Design Spec Colors:
 * - bg_err (removed): #3c1923 (red-tinted background)
 * - bg_acc (added): #193223 (green-tinted background)
 * - bg_err_hl (removed highlight): #64283a (brighter red for changed chars)
 * - bg_acc_hl (added highlight): #285038 (brighter green for changed chars)
 *
 * Uses JetBrains Mono for diff content (applied at container level).
 */
const lineClasses = {
  /** Hunk header styling - subtle blue accent for navigation */
  hunk: 'bg-white/[0.02] text-muted/50 px-2 py-1 text-xs border-l-4 border-blue-500/30',
  /** Added lines - green-tinted background (#193223) */
  addition: 'text-green-300 border-l-4 border-green-400',
  /** Removed lines - red-tinted background (#3c1923) */
  deletion: 'text-red-300 border-l-4 border-red-400',
  /** Context lines - neutral dark background */
  context: 'bg-surface-overlay text-secondary border-l-4 border-transparent',
};

/**
 * Inline styles for precise color control per M4 spec.
 * These hex values match the design system exactly.
 */
const lineStyles = {
  /** Added line background: #193223 */
  addition: { 'background-color': '#193223' },
  /** Removed line background: #3c1923 */
  deletion: { 'background-color': '#3c1923' },
};

/**
 * Highlight classes for intra-line character changes.
 * Uses brighter background colors to indicate exactly which characters changed.
 */
const highlightClasses = {
  /** Added character highlight: #285038 (brighter green) */
  addition: 'rounded px-0.5',
  /** Removed character highlight: #64283a (brighter red) */
  deletion: 'rounded px-0.5',
};

/**
 * Inline styles for highlight ranges per M4 spec.
 */
const highlightStyles = {
  /** Brighter green for added characters: #285038 */
  addition: { 'background-color': '#285038' },
  /** Brighter red for removed characters: #64283a */
  deletion: { 'background-color': '#64283a' },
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

  // Get inline style for line background (addition/deletion only)
  const lineStyle = () => {
    const type = lineType();
    if (type === 'addition' || type === 'deletion') {
      return lineStyles[type];
    }
    return undefined;
  };

  return (
    <div
      class="flex"
      classList={{ [lineClasses[lineType()]]: true }}
      style={lineStyle()}
      role="row"
      aria-label={ariaLabel()}
      data-diff-line-type={lineType()}
    >
      <div
        class="w-12 pr-2 text-right text-white/[0.25] text-[12px] select-none"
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
            highlightStyles[lineType() as 'addition' | 'deletion'],
          )
        ) : (
          highlightSyntax(lineContent() || '\u00A0')
        )}
      </div>
    </div>
  );
}

// =============================================================================
// HunkExpander Component
// =============================================================================

/**
 * Expandable context separator between hunks.
 * Shows a visual expand target indicating hidden context lines.
 */
function HunkExpander(_props: { hunkHeader: string }): JSX.Element {
  return (
    <div
      class="flex items-center gap-2 px-3 py-1 text-[10px] text-muted hover:text-brand-primary hover:bg-cyan-400/5 cursor-pointer transition-colors group"
      title="Expand to show more context lines"
    >
      <div class="flex-1 border-t border-dashed border-default group-hover:border-cyan-400/30" />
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
      <div class="flex-1 border-t border-dashed border-default group-hover:border-cyan-400/30" />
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
// Main DiffViewer Component
// =============================================================================

/**
 * DiffViewer component with lazy loading support for large diffs.
 *
 * **Features**:
 * - Syntax highlighting for code
 * - Intra-line diff highlighting for character-level changes
 * - Line-level background colors (green for additions, red for deletions)
 * - Hunk headers with "@@ -old,count +new,count @@" format
 * - Progressive loading for large diffs
 * - Accessibility support with ARIA labels
 * - Support for SessionDiffEvent (oldText/newText) input format
 *
 * **Performance**:
 * - Diffs with more than 100 lines are loaded progressively
 * - Initial batch loads immediately, subsequent batches on scroll
 * - Reduces initial render time for large diffs
 *
 * **Input Modes**:
 * 1. Unified diff content via `content` prop
 * 2. Raw text via `oldText` and `newText` props (SessionDiffEvent format)
 */
export const DiffViewer = (props: DiffViewerProps) => {
  // Create ViewModel instance for computing diffs from old/new text
  const vm = new DiffViewerVM({ files: [] });

  // Compute diff lines based on input mode
  const allLines = createMemo((): DiffLineProps[] => {
    // Mode 1: oldText/newText provided - compute diff with intra-line highlighting
    if (props.oldText !== undefined && props.newText !== undefined) {
      const vmLines = vm.computeDiffFromText({
        oldText: props.oldText,
        newText: props.newText,
      });
      // Convert VMDiffLine to DiffLineProps
      // Note: We must conditionally add optional properties to satisfy exactOptionalPropertyTypes
      return vmLines.map(line => {
        const lineNum = line.newLineNumber ?? line.oldLineNumber;
        const result: DiffLineProps = {
          type: line.type,
          content: line.content,
        };
        if (lineNum !== null) {
          result.lineNumber = lineNum;
        }
        if (line.highlightRanges) {
          result.highlightRanges = line.highlightRanges;
        }
        return result;
      });
    }

    // Mode 2: content provided - parse unified diff
    if (props.content) {
      return parseDiff(props.content);
    }

    // No input provided
    return [];
  });

  const totalLineCount = createMemo(() => allLines().length);

  // Determine if lazy loading should be enabled
  const shouldLazyLoad = createMemo(() => {
    if (props.lazyLoad === false) return false;
    return totalLineCount() > LAZY_LOAD_THRESHOLD;
  });

  const initialLines = () => props.initialLines ?? DEFAULT_INITIAL_LINES;
  const batchSize = () => props.batchSize ?? DEFAULT_BATCH_SIZE;

  // Batch lazy loading for large diffs
  const { visibleCount, hasMore, setSentinelRef, loadMore } = useLazyLoadBatch(totalLineCount, {
    initialBatch: initialLines(),
    batchSize: batchSize(),
    rootMargin: '200px 0px',
  });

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
        {(line, index) => (
          <>
            <Show when={line.type === 'hunk' && index() > 0}>
              <HunkExpander hunkHeader={line.content} />
            </Show>
            <DiffLine line={line} />
          </>
        )}
      </For>

      {/* Sentinel and load more section for lazy loading */}
      <Show when={shouldLazyLoad() && hasMore()}>
        <div
          ref={setSentinelRef}
          class="flex items-center justify-center p-4 bg-surface-overlay border-t border-default"
        >
          <button
            onClick={loadMore}
            class={`
              px-4 py-2 text-sm font-medium
              bg-surface-hover hover:bg-surface-hover
              text-primary rounded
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
          class="flex items-center justify-center p-2 text-sm text-muted bg-surface-overlay border-t border-default"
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
    <div ref={setRef} style={{ 'min-height': shouldLoad() ? undefined : `${estimatedHeight()}px` }}>
      <Show when={shouldLoad()} fallback={<DiffPlaceholder lineCount={estimatedLineCount()} />}>
        <DiffViewer content={props.content} />
      </Show>
    </div>
  );
};

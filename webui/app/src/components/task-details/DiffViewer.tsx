/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, JSX } from 'solid-js';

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

type DiffViewerProps = {
  content: string;
};

export const DiffViewer = (props: DiffViewerProps) => {
  const lines = () => parseDiff(props.content);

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

  return (
    <div class="font-mono text-sm leading-relaxed">
      <For each={lines()}>
        {line => (
          <div class="flex" classList={{ [lineClasses[line.type]]: true }}>
            <div class="w-12 pr-2 text-right text-gray-500 select-none">
              {line.lineNumber || ''}
            </div>
            <div class="flex-1 pl-2">
              {line.type === 'hunk' ? (
                <span class="font-bold">{line.content}</span>
              ) : line.type === 'addition' || line.type === 'deletion' ? (
                renderContentWithHighlights(
                  line.content || '\u00A0',
                  line.highlightRanges,
                  highlightClasses[line.type]
                )
              ) : (
                highlightSyntax(line.content || '\u00A0')
              )}
            </div>
          </div>
        )}
      </For>
    </div>
  );
};

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * OutputInspectionModal -- Modal for examining large command outputs.
 *
 * This component provides a modal for inspecting command output:
 * - Text view with syntax highlighting and stderr gutter
 * - Binary hex viewer mode (Hex bytes | ASCII representation)
 * - View mode toggle (text/binary)
 * - Copy to clipboard functionality
 *
 * **PRD Reference**: Agent-Activity-TUI-PRD.md - Output Inspection Modal section.
 *
 * **Design Guidelines**:
 * - Colours: the semantic tokens of app.css (surfaces, text, borders, brand, status)
 * - Background: gray-900 (modal body)
 * - stderr rows: the error status tint (8 % row, 15 % gutter) with the
 *   status text colour and a `!` glyph in the gutter; a stderr warning line
 *   ([WARN], npm WARN, warning:) takes the warning status and a `▲` glyph
 * - Typography: JetBrains Mono for output content
 * - Animations: 0.2s for interactions
 */

import { createMemo, createSignal, Show, For, type JSX } from 'solid-js';
import { format, t, tn } from '../../l10n';
import { Modal } from '../common/Modal.js';
import { barIconButtonClass } from './bar-icon-button.js';
import { viewGroupLabel } from './TaskProgressViewer.js';

import {
  hex2,
  asciiOf,
  formatBytes,
  hexLines,
  isTextBytes,
  pipeView,
} from '../../lib/pipe-bytes.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Output line with source information.
 */
export interface OutputLine {
  /** Line content */
  content: string;
  /** Whether this line is from stderr */
  isStderr: boolean;
}

/**
 * Props for the OutputInspectionModal component.
 */
export interface OutputInspectionModalProps {
  /** Whether the modal is open */
  isOpen: boolean;
  /** Callback when the modal should close */
  onClose: () => void;
  /** Command that produced this output */
  command: string;
  /** Output lines with stderr indication */
  lines: OutputLine[];
  /** Total byte count for display */
  totalBytes: number;
  /** Exit code of the command (`null`: not reported or still running; no status chip) */
  exitCode: number | null;
  /**
   * The raw bytes to inspect (e.g. what flowed through one pipe of a
   * pipeline). Text bytes (UTF-8, no control characters but tab, newline,
   * carriage return and ANSI colour) show as text when `lines` is empty;
   * binary bytes open in the hex view (offset | hex | ASCII) of the bytes
   * themselves. Optional: without it the modal shows `lines` as before.
   */
  bytes?: Uint8Array;
  /** The header's text instead of `$ command` (e.g. which pipe the bytes flowed through). */
  title?: string;
}

/** The hex view of `bytes` shows at most this much (the footer says what is left). */
const HEX_VIEW_LIMIT = 64 * 1024;

/**
 * View mode for output display.
 */
type ViewMode = 'text' | 'hex';

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Converts a string to hex representation.
 *
 * @param str - The string to convert
 * @returns Array of hex bytes and whether each byte is from stderr
 */
function stringToHex(
  str: string,
  isStderr: boolean,
): Array<{ hex: string; char: string; isStderr: boolean }> {
  const result: Array<{ hex: string; char: string; isStderr: boolean }> = [];
  for (let i = 0; i < str.length; i++) {
    const charCode = str.charCodeAt(i);
    result.push({
      hex: charCode.toString(16).padStart(2, '0').toUpperCase(),
      char: charCode >= 32 && charCode <= 126 ? str[i]! : '.',
      isStderr,
    });
  }
  return result;
}

/**
 * Chunks an array into groups of a specified size.
 *
 * @param arr - The array to chunk
 * @param size - The chunk size
 * @returns Array of chunks
 */
function chunkArray<T>(arr: T[], size: number): T[][] {
  const chunks: T[][] = [];
  for (let i = 0; i < arr.length; i += size) {
    chunks.push(arr.slice(i, i + size));
  }
  return chunks;
}

// =============================================================================
// Sub-components
// =============================================================================

/** A stderr line that is a warning, not an error ([WARN], npm WARN, warning:). */
const WARNING_LINE = /^\s*(\[warn(ing)?\]|npm warn\b|warn(ing)?(:|\s))/i;

/** How a line reads: stdout, a stderr warning or other stderr. */
function lineKind(line: OutputLine): 'stdout' | 'warning' | 'stderr' {
  if (!line.isStderr) return 'stdout';
  return WARNING_LINE.test(line.content) ? 'warning' : 'stderr';
}

/** Row tint, gutter tint and edge, text colour and gutter glyph of each kind (the status tokens). */
const LINE_STYLE = {
  stdout: { row: '', gutter: 'border-bdr', text: 'text-primary', glyph: '' },
  warning: {
    row: 'bg-[var(--output-warning-bg)]',
    gutter: 'bg-[var(--output-warning-gutter)] border-status-warning/40',
    text: 'text-status-warning-text',
    glyph: '▲',
  },
  stderr: {
    row: 'bg-[var(--output-error-bg)]',
    gutter: 'bg-[var(--output-error-gutter)] border-status-error/40',
    text: 'text-status-error-text',
    glyph: '!',
  },
} as const;

/** The gutter's tooltip and the glyph's name for a line of each kind; none for stdout. */
function lineKindLabel(kind: 'stdout' | 'warning' | 'stderr'): string | undefined {
  switch (kind) {
    case 'warning':
      return format(t`stderr warning`);
    case 'stderr':
      return format(t({ ctx: 'output stream' })`stderr`);
    default:
      return undefined;
  }
}

/** The shell's 128 + n exit codes of the usual terminating signals. */
const SIGNALS: Record<number, string> = {
  129: 'SIGHUP',
  130: 'SIGINT',
  131: 'SIGQUIT',
  134: 'SIGABRT',
  137: 'SIGKILL',
  139: 'SIGSEGV',
  141: 'SIGPIPE',
  143: 'SIGTERM',
};

/** The signal an exit code reports, if it is one of the usual ones. */
function signalOf(exitCode: number | null): string | undefined {
  return exitCode === null ? undefined : SIGNALS[exitCode];
}

/**
 * Text view component for displaying output lines.
 */
function TextView(props: { lines: OutputLine[] }): JSX.Element {
  return (
    <div
      class="popup-scroll font-mono text-sm overflow-auto max-h-[60vh] [font-variant-ligatures:none]"
      dir="ltr"
      data-testid="text-view"
    >
      <For each={props.lines}>
        {(line, index) => {
          const kind = lineKind(line);
          const style = LINE_STYLE[kind];
          const label = lineKindLabel(kind);
          return (
            <div
              class={`flex ${style.row}`}
              data-testid={`output-line-${index()}`}
              data-kind={kind}
            >
              {/* Line number and the stderr glyph: the gutter */}
              <div
                class={`flex w-14 flex-shrink-0 select-none items-baseline gap-1 border-e py-0.5 ps-1 pe-2 text-secondary ${style.gutter}`}
                title={label}
              >
                <span
                  class={`w-3 flex-none text-center text-[11px] font-bold ${style.text}`}
                  aria-label={label}
                >
                  {style.glyph}
                </span>
                <span class="flex-1 text-end">{index() + 1}</span>
              </div>
              {/* Content */}
              <pre class={`flex-1 px-3 py-0.5 whitespace-pre-wrap break-all ${style.text}`}>
                {line.content || ' '}
              </pre>
            </div>
          );
        }}
      </For>
    </div>
  );
}

/**
 * Hex view component for displaying binary output.
 */
function HexView(props: { lines: OutputLine[] }): JSX.Element {
  // Convert all lines to hex bytes
  const allBytes = () => {
    const bytes: Array<{ hex: string; char: string; isStderr: boolean }> = [];
    for (const line of props.lines) {
      bytes.push(...stringToHex(line.content + '\n', line.isStderr));
    }
    return bytes;
  };

  // Chunk into rows of 16 bytes
  const rows = () => chunkArray(allBytes(), 16);

  return (
    <div
      class="popup-scroll font-mono text-sm overflow-auto max-h-[60vh]"
      dir="ltr"
      data-testid="hex-view"
    >
      <For each={rows()}>
        {(row, rowIndex) => (
          <div class="flex hover:bg-surface-hover/50" data-testid={`hex-row-${rowIndex()}`}>
            {/* Offset */}
            <div class="w-20 flex-shrink-0 px-2 py-0.5 text-muted select-none">
              {(rowIndex() * 16).toString(16).padStart(8, '0').toUpperCase()}
            </div>

            {/* Hex bytes */}
            <div class="flex-shrink-0 px-2 py-0.5 flex gap-1">
              <For each={row}>
                {(byte, byteIndex) => (
                  <>
                    <span class={byte.isStderr ? 'text-status-error-text' : 'text-brand'}>
                      {byte.hex}
                    </span>
                    {/* Add extra space after 8 bytes */}
                    {byteIndex() === 7 && <span class="w-2" />}
                  </>
                )}
              </For>
              {/* Pad remaining space if row is incomplete */}
              <For each={Array(16 - row.length).fill(null)}>
                {(_, i) => (
                  <>
                    <span class="text-muted">{'  '}</span>
                    {row.length + i() === 7 && <span class="w-2" />}
                  </>
                )}
              </For>
            </div>

            {/* Separator */}
            <div class="w-px bg-default mx-2" />

            {/* ASCII representation */}
            <div class="flex-1 px-2 py-0.5">
              <For each={row}>
                {byte => (
                  <span class={byte.isStderr ? 'text-status-error-text' : 'text-primary'}>
                    {byte.char}
                  </span>
                )}
              </For>
            </div>
          </div>
        )}
      </For>
    </div>
  );
}

/**
 * Hex view of raw bytes: offset | 16 bytes in two groups of 8 | ASCII, runs
 * of identical lines folded into `*` (as `hexdump -C`).
 */
function BytesHexView(props: { bytes: Uint8Array }): JSX.Element {
  const rows = createMemo(() => hexLines(props.bytes, HEX_VIEW_LIMIT, 16));
  /** One byte: text colour, `00` muted; a missing byte keeps the column. */
  const cell = (b: number | undefined, k: number) => (
    <>
      {k === 0 ? '' : k === 8 ? '  ' : ' '}
      {b === undefined ? (
        '  '
      ) : (
        <span class={b === 0 ? 'text-muted' : undefined}>{hex2(b).toUpperCase()}</span>
      )}
    </>
  );
  return (
    <div
      class="popup-scroll font-mono text-sm overflow-auto max-h-[60vh] py-1"
      dir="ltr"
      data-testid="hex-view"
      data-hex-source="bytes"
    >
      <For each={rows()}>
        {(row, rowIndex) => (
          <div
            class="flex whitespace-pre hover:bg-surface-hover/50"
            data-testid={`hex-row-${rowIndex()}`}
          >
            <div class="w-24 flex-shrink-0 px-2 py-0.5 text-muted select-none tabular-nums">
              {row.offset.toUpperCase()}
            </div>
            <Show when={!row.repeat} fallback={<div class="px-2 py-0.5 text-muted">*</div>}>
              <div class="flex-shrink-0 px-2 py-0.5 text-primary" data-testid="hex-bytes">
                {Array.from({ length: 16 }, (_, k) => cell(row.bytes[k], k))}
              </div>
              <div class="w-px bg-default mx-2" />
              <div class="flex-1 px-2 py-0.5 text-primary" data-testid="hex-ascii">
                {row.bytes.map(asciiOf).join('')}
              </div>
            </Show>
          </div>
        )}
      </For>
    </div>
  );
}

// =============================================================================
// Component
// =============================================================================

/**
 * OutputInspectionModal component for examining command output.
 *
 * Features:
 * - Text view with line numbers and stderr gutter
 * - Hex view with offset, hex bytes, and ASCII representation
 * - View mode toggle
 * - Copy to clipboard
 * - Output statistics (bytes, lines, exit code)
 */
export function OutputInspectionModal(props: OutputInspectionModalProps): JSX.Element {
  // Reactive: the panel mounts while `isOpen` is true and unmounts when it turns
  // false (it used to read `isOpen` once, so a closed-at-first modal never opened).
  return (
    <Show when={props.isOpen}>
      <OutputInspectionPanel {...props} />
    </Show>
  );
}

/** The copy button's name (and its tooltip until a copy succeeds). */
const copyOutputLabel = () => format(t`Copy output`);

/** The open modal (mounted only while `isOpen`). */
function OutputInspectionPanel(props: OutputInspectionModalProps): JSX.Element {
  /** The raw bytes are binary: they open in the hex view of the bytes themselves. */
  const binary = createMemo(() => props.bytes !== undefined && !isTextBytes(props.bytes));
  /** The lines shown: `lines`, or the text of `bytes` when no lines were given. */
  const lines = createMemo((): OutputLine[] => {
    if (props.lines.length > 0 || !props.bytes || binary()) return props.lines;
    const view = pipeView(props.bytes, Infinity);
    return view.kind === 'text' ? view.lines.map(content => ({ content, isStderr: false })) : [];
  });
  const [viewMode, setViewMode] = createSignal<ViewMode>(binary() ? 'hex' : 'text');
  const [isCopied, setIsCopied] = createSignal(false);

  // Get full output as string
  const fullOutput = () =>
    binary() && props.bytes
      ? Array.from(props.bytes.subarray(0, HEX_VIEW_LIMIT), hex2).join(' ')
      : lines()
          .map(l => l.content)
          .join('\n');

  // Statistics
  const warningLineCount = () => lines().filter(l => lineKind(l) === 'warning').length;
  const stderrLineCount = () => lines().filter(l => lineKind(l) === 'stderr').length;

  // The footer's and header's texts.
  const outputLabel = () => {
    const command = props.command;
    return format(
      t({ comment: 'command: the shell command that produced the output' })`Output of ${command}`,
    );
  };
  const exitCodeTitle = () => {
    const code = props.exitCode;
    return format(
      t({ comment: 'code: the exit code of the command, a number' })`exit code ${code}`,
    );
  };
  const exitChipText = () => {
    const code = props.exitCode;
    if (code === 0) return format(t({ ctx: 'command exit status' })`SUCCESS`);
    return (
      signalOf(code) ??
      format(t({ comment: 'code: the exit code of the command, a number' })`EXIT ${code}`)
    );
  };
  const bytesTitle = () => {
    const count = props.totalBytes;
    return format(tn('{$count :number} byte', '{$count :number} bytes', { count }));
  };
  const linesLabel = () => {
    const count = lines().length;
    return format(tn('{$count} line', '{$count} lines', { count }));
  };
  const truncatedLabel = () => {
    const size = formatBytes(HEX_VIEW_LIMIT);
    const count = (props.bytes?.length ?? 0) - HEX_VIEW_LIMIT;
    return format(
      tn(
        'first {$size} shown, {$count :number} more byte',
        'first {$size} shown, {$count :number} more bytes',
        { count, size },
        { comment: 'size: the amount of the bytes the hex view shows, such as 64 KiB' },
      ),
    );
  };
  const stderrLinesLabel = () => {
    const count = stderrLineCount();
    return format(tn('{$count} stderr line', '{$count} stderr lines', { count }));
  };
  const warningsLabel = () => {
    const count = warningLineCount();
    return format(tn('{$count} warning', '{$count} warnings', { count }));
  };

  // Handle copy
  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(fullOutput());
      setIsCopied(true);
      setTimeout(() => setIsCopied(false), 1500);
    } catch {
      // Clipboard API may fail in some contexts
    }
  };

  return (
    <Modal
      title={
        <code
          class="block truncate font-mono text-[13px] font-medium [font-variant-ligatures:none]"
          title={props.command}
          dir="ltr"
          data-testid="output-inspection-title"
        >
          {props.title ?? `$ ${props.command}`}
        </code>
      }
      ariaLabel={outputLabel()}
      onClose={() => props.onClose()}
      size="lg"
      testId="output-inspection-modal"
      backdropTestId="output-inspection-overlay"
      closeTestId="close-button"
      panelAttrs={{ 'data-view-mode': viewMode() }}
      bodyClass="bg-surface-inset"
      headerStart={
        <Show when={props.exitCode !== null}>
          <span
            class={`flex-none rounded px-2 py-0.5 font-mono text-xs font-medium ${
              props.exitCode === 0
                ? 'bg-status-success/15 text-status-success-text'
                : signalOf(props.exitCode)
                  ? 'bg-status-warning/15 text-status-warning-text'
                  : 'bg-status-error/15 text-status-error-text'
            }`}
            title={props.exitCode === 0 ? undefined : exitCodeTitle()}
            data-testid="output-exit-chip"
          >
            {exitChipText()}
          </span>
        </Show>
      }
      headerActions={
        <>
          {/* View mode toggle */}
          <div class="segmented" role="group" aria-label={viewGroupLabel()}>
            <button
              type="button"
              onClick={() => setViewMode('text')}
              class="segmented-item"
              aria-pressed={viewMode() === 'text'}
              data-testid="view-mode-text"
            >
              {format(t({ ctx: 'output view' })`Text`)}
            </button>
            <button
              type="button"
              onClick={() => setViewMode('hex')}
              class="segmented-item"
              aria-pressed={viewMode() === 'hex'}
              data-testid="view-mode-hex"
            >
              {format(t({ ctx: 'output view' })`Hex`)}
            </button>
          </div>

          {/* Copy button */}
          <button
            type="button"
            onClick={handleCopy}
            class={barIconButtonClass()}
            title={isCopied() ? format(t`Copied!`) : copyOutputLabel()}
            aria-label={copyOutputLabel()}
            data-testid="copy-button"
          >
            <Show
              when={!isCopied()}
              fallback={
                <svg
                  class="h-4 w-4 text-status-success"
                  fill="none"
                  stroke="currentColor"
                  viewBox="0 0 24 24"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M5 13l4 4L19 7"
                  />
                </svg>
              }
            >
              <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                />
              </svg>
            </Show>
          </button>
        </>
      }
      footerStart={
        <div class="flex items-center gap-4 tabular-nums">
          <span title={bytesTitle()}>{formatBytes(props.totalBytes)}</span>
          <Show
            when={!binary()}
            fallback={<span>{format(t({ ctx: 'output kind' })`binary`)}</span>}
          >
            <span>{linesLabel()}</span>
          </Show>
          <Show when={binary() && props.bytes && props.bytes.length > HEX_VIEW_LIMIT}>
            <span>{truncatedLabel()}</span>
          </Show>
          <Show when={stderrLineCount() > 0}>
            <span class="text-status-error-text">{stderrLinesLabel()}</span>
          </Show>
          <Show when={warningLineCount() > 0}>
            <span class="text-status-warning-text">{warningsLabel()}</span>
          </Show>
        </div>
      }
    >
      <Show
        when={viewMode() === 'text'}
        fallback={
          <Show when={props.bytes} fallback={<HexView lines={lines()} />}>
            {bytes => <BytesHexView bytes={bytes()} />}
          </Show>
        }
      >
        <Show
          when={!binary()}
          fallback={
            <div class="px-4 py-3 text-sm text-secondary" data-testid="text-view">
              {format(t`Binary output: shown in the Hex view.`)}
            </div>
          }
        >
          <Show
            when={lines().length > 0}
            fallback={
              <div class="px-4 py-6 text-center text-[13px] text-muted" data-testid="text-view">
                {format(t`No output`)}
              </div>
            }
          >
            <TextView lines={lines()} />
          </Show>
        </Show>
      </Show>
    </Modal>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default OutputInspectionModal;

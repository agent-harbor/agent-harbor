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
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background: gray-900 (modal body)
 * - Stderr gutter: red-500/20 background
 * - Typography: JetBrains Mono for output content
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, For, type JSX } from 'solid-js';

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
  /** Exit code of the command */
  exitCode: number;
}

/**
 * View mode for output display.
 */
type ViewMode = 'text' | 'hex';

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Formats a byte count into a human-readable string.
 *
 * @param bytes - The number of bytes
 * @returns Formatted string (e.g., "1.2 KB")
 */
function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(1))} ${sizes[i]}`;
}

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

/**
 * Text view component for displaying output lines.
 */
function TextView(props: { lines: OutputLine[] }): JSX.Element {
  return (
    <div class="font-mono text-sm overflow-auto max-h-[60vh]" data-testid="text-view">
      <For each={props.lines}>
        {(line, index) => (
          <div
            class={`
              flex
              ${line.isStderr ? 'bg-red-500/10' : ''}
            `}
            data-testid={`output-line-${index()}`}
          >
            {/* Line number */}
            <div
              class={`
                w-12 flex-shrink-0 px-2 py-0.5
                text-right text-muted
                select-none
                border-r
                ${line.isStderr ? 'bg-red-500/20 border-red-500/30' : 'border-default'}
              `}
            >
              {index() + 1}
            </div>
            {/* Stderr gutter indicator */}
            <div
              class={`
                w-1 flex-shrink-0
                ${line.isStderr ? 'bg-red-500' : ''}
              `}
              title={line.isStderr ? 'stderr' : undefined}
            />
            {/* Content */}
            <pre
              class={`
                flex-1 px-3 py-0.5
                whitespace-pre-wrap break-all
                ${line.isStderr ? 'text-status-error' : 'text-primary'}
              `}
            >
              {line.content || ' '}
            </pre>
          </div>
        )}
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
    <div class="font-mono text-sm overflow-auto max-h-[60vh]" data-testid="hex-view">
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
                    <span class={byte.isStderr ? 'text-status-error' : 'text-cyan-400'}>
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
                    <span class="text-gray-700">{'  '}</span>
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
                  <span class={byte.isStderr ? 'text-status-error' : 'text-primary'}>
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
  const [viewMode, setViewMode] = createSignal<ViewMode>('text');
  const [isCopied, setIsCopied] = createSignal(false);

  // Get full output as string
  const fullOutput = () => props.lines.map(l => l.content).join('\n');

  // Statistics
  const stderrLineCount = () => props.lines.filter(l => l.isStderr).length;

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

  // Handle close
  const handleClose = () => {
    props.onClose();
  };

  // Handle keyboard events
  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      handleClose();
    }
  };

  // Don't render if not open
  if (!props.isOpen) {
    return <></>;
  }

  return (
    <div
      class={`
        fixed inset-0 z-50
        flex items-center justify-center
        bg-black/50 backdrop-blur-sm
      `}
      onClick={handleClose}
      onKeyDown={handleKeyDown}
      data-testid="output-inspection-overlay"
    >
      {/* Modal panel */}
      <div
        class={`
          w-full max-w-4xl mx-4
          bg-surface-overlay border border-default
          rounded-lg shadow-2xl
          overflow-hidden
        `}
        onClick={e => e.stopPropagation()}
        data-testid="output-inspection-modal"
      >
        {/* Header */}
        <div
          class={`
            flex items-center justify-between
            px-4 py-3
            border-b border-default
            bg-surface-overlay
          `}
        >
          <div class="flex items-center gap-3">
            <div
              class={`
                px-2 py-1 rounded
                text-xs font-mono
                ${props.exitCode === 0 ? 'bg-status-success/20 text-status-success' : 'bg-status-error/20 text-status-error'}
              `}
            >
              {props.exitCode === 0 ? 'SUCCESS' : `EXIT ${props.exitCode}`}
            </div>
            <code class="text-sm text-primary font-mono truncate max-w-md" title={props.command}>
              $ {props.command}
            </code>
          </div>

          <div class="flex items-center gap-2">
            {/* View mode toggle */}
            <div class="flex items-center bg-surface-hover rounded-md p-0.5">
              <button
                onClick={() => setViewMode('text')}
                class={`
                  px-3 py-1 rounded text-xs font-medium
                  transition-colors duration-200
                  ${viewMode() === 'text' ? 'bg-default text-heading' : 'text-gray-400 hover:text-primary'}
                `}
                data-testid="view-mode-text"
              >
                Text
              </button>
              <button
                onClick={() => setViewMode('hex')}
                class={`
                  px-3 py-1 rounded text-xs font-medium
                  transition-colors duration-200
                  ${viewMode() === 'hex' ? 'bg-default text-heading' : 'text-gray-400 hover:text-primary'}
                `}
                data-testid="view-mode-hex"
              >
                Hex
              </button>
            </div>

            {/* Copy button */}
            <button
              onClick={handleCopy}
              class={`
                p-1.5 rounded
                text-secondary
                hover:text-heading hover:bg-surface-hover
                transition-colors duration-200
              `}
              title={isCopied() ? 'Copied!' : 'Copy output'}
              data-testid="copy-button"
            >
              <Show
                when={!isCopied()}
                fallback={
                  <svg
                    class="w-4 h-4 text-green-400"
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
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M8 16H6a2 2 0 01-2-2V6a2 2 0 012-2h8a2 2 0 012 2v2m-6 12h8a2 2 0 002-2v-8a2 2 0 00-2-2h-8a2 2 0 00-2 2v8a2 2 0 002 2z"
                  />
                </svg>
              </Show>
            </button>

            {/* Close button */}
            <button
              onClick={handleClose}
              class={`
                p-1.5 rounded
                text-secondary
                hover:text-heading hover:bg-surface-hover
                transition-colors duration-200
              `}
              title="Close"
              aria-label="Close modal"
              data-testid="close-button"
            >
              <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </div>
        </div>

        {/* Content */}
        <div class="bg-surface-page">
          <Show when={viewMode() === 'text'} fallback={<HexView lines={props.lines} />}>
            <TextView lines={props.lines} />
          </Show>
        </div>

        {/* Footer with statistics */}
        <div
          class={`
            flex items-center justify-between
            px-4 py-2
            border-t border-default
            bg-surface-overlay/50
            text-xs text-muted
          `}
        >
          <div class="flex items-center gap-4">
            <span>{formatBytes(props.totalBytes)}</span>
            <span>{props.lines.length} lines</span>
            <Show when={stderrLineCount() > 0}>
              <span class="text-status-error">{stderrLineCount()} stderr lines</span>
            </Show>
          </div>
          <div class="text-muted">
            Press <kbd class="px-1 py-0.5 bg-surface-hover rounded text-secondary">Esc</kbd> to
            close
          </div>
        </div>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default OutputInspectionModal;

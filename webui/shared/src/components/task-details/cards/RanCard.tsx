/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * RanCard -- Card for RAN (shell execution) events with pipeline visualization.
 *
 * This component renders command execution events with:
 * - Per-segment exit code coloring (green success, red failure, gray skipped)
 * - Output size indicators
 * - Command syntax highlighting
 * - Stderr gutter indicator
 * - Stop button for running commands
 *
 * **M0.6 Implementation**: Specialized card for command execution events.
 * The command line is the feed's one `CommandLine` (CommandLine.tsx,
 * FST-B-32): status-coloured names, `| ~1.2 KB` inlay byte counters.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Success: #10b981 (green-500)
 * - Failure: #ef4444 (red-500)
 * - Skipped: #6b7280 (gray-500)
 * - Typography: Manrope for UI, JetBrains Mono for code
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';
import { OutputInspectionModal, type OutputLine } from '../OutputInspectionModal.js';
import { Tooltip } from '../../common/Tooltip/index.js';
import { LinkifiedText, type OpenFileLinkHandler } from '../LinkifiedText.js';
import { SPAN_ACTIVITY, type LinkSpan } from '../../../lib/hit-test.js';
import { formatBytes } from '../../../lib/pipe-bytes.js';
import { CommandLine, type PipelineStage } from './CommandLine.js';

export {
  CommandLine,
  PipelineCommandDisplay,
  stageFromCapture,
  type CommandLineProps,
  type PipelineCommandDisplayProps,
  type PipelineOperator,
  type PipelineStage,
  type PipelineStageStatus,
} from './CommandLine.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the RanCard component.
 */
export interface RanCardProps {
  /** The row's index in the feed: every other row gets a faint tint (ActivityCard). */
  index?: number | undefined;
  /** The command that was executed */
  command: string;
  /** Command output (stdout/stderr combined) */
  output?: string;
  /** Exit code (undefined if still running) */
  exitCode?: number;
  /** Pipeline stages for multi-command pipelines */
  pipelineStages?: PipelineStage[];
  /** Whether the command is still running */
  isRunning?: boolean;
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
  /** Callback when stop button is clicked */
  onStop?: () => void;
  /** Sender name for the activity card header */
  senderName?: string;
  /** The sender's tooltip: the full model id behind a model's name. */
  senderTitle?: string | undefined;
  /**
   * Click-to-open link spans resolved for the command `output` (activity spans,
   * char ranges into the full `output` text). Detected file paths in the output
   * render as links.
   */
  linkSpans?: LinkSpan[];
  /** Invoked when a file link in the output is opened. */
  onOpenFileLink?: OpenFileLinkHandler;
}

/**
 * Translate whole-`output` activity spans into spans local to one line, given
 * the line's start offset within the full output. Only spans fully contained in
 * the line are kept (a resolved path never spans a newline).
 */
function spansForLine(
  spans: LinkSpan[] | undefined,
  lineStart: number,
  lineLength: number,
): LinkSpan[] {
  if (!spans || spans.length === 0) return [];
  const lineEnd = lineStart + lineLength;
  const local: LinkSpan[] = [];
  for (const span of spans) {
    if (span.kind !== SPAN_ACTIVITY) continue;
    if (span.start >= lineStart && span.end <= lineEnd) {
      local.push({ ...span, start: span.start - lineStart, end: span.end - lineStart });
    }
  }
  return local;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Checks if a line appears to be stderr output.
 *
 * Simple heuristic: lines starting with common error prefixes.
 *
 * @param line - The output line
 * @returns True if the line appears to be stderr
 */
function isStderrLine(line: string): boolean {
  const lowerLine = line.toLowerCase();
  return (
    lowerLine.startsWith('error:') ||
    lowerLine.startsWith('err:') ||
    lowerLine.startsWith('warn:') ||
    lowerLine.startsWith('warning:') ||
    lowerLine.startsWith('fatal:') ||
    lowerLine.includes('[error]') ||
    lowerLine.includes('[err]') ||
    lowerLine.includes('[warn]') ||
    lowerLine.includes('[fatal]')
  );
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Output display with stderr gutter indicator.
 */
function OutputDisplay(props: {
  output: string;
  onInspect?: () => void;
  linkSpans?: LinkSpan[];
  onOpenFileLink?: OpenFileLinkHandler;
}): JSX.Element {
  const [isExpanded, setIsExpanded] = createSignal(false);
  const lines = () => props.output.split('\n');
  const visibleLines = () => (isExpanded() ? lines() : lines().slice(0, 10));
  const hasMore = () => lines().length > 10;
  /**
   * FST-B-35: a lean gutter as wide as the LARGEST line number's digits
   * (reserved for the full output, so expanding never moves a line), in
   * smaller tabular numbers, a hairline instead of padding.
   */
  const gutterWidth = () => `${String(lines().length).length}ch`;

  // Byte/char offset of the first character of each line within the full output
  // (lines are '\n'-joined, so each newline adds one char). Used to translate
  // whole-output activity spans into per-line spans.
  const lineOffsets = () => {
    const offsets: number[] = [];
    let offset = 0;
    for (const line of lines()) {
      offsets.push(offset);
      offset += line.length + 1; // + newline
    }
    return offsets;
  };

  return (
    <div class="mt-2" data-testid="output-display">
      <div class="bg-surface-page rounded-md border border-bdr overflow-hidden">
        {/* Output lines */}
        <div class={`overflow-x-auto ${!isExpanded() && hasMore() ? 'max-h-60' : ''}`}>
          <pre class="text-xs">
            <For each={visibleLines()}>
              {(line, index) => {
                const isError = isStderrLine(line);
                return (
                  <div
                    class={`
                      flex hover:bg-surface-overlay/50
                      ${isError ? 'bg-red-950/20' : ''}
                    `}
                    data-testid={`output-line-${index()}`}
                  >
                    {/* Line number gutter (FST-B-35): digits wide, a hairline edge. */}
                    <span
                      class={`
                        flex-shrink-0 text-right pl-1 pr-1 py-0.5 text-[11px] leading-4
                        tabular-nums text-muted select-none border-r
                        ${isError ? 'border-red-500/50 bg-red-950/30' : 'border-bdr'}
                      `}
                      style={{ width: gutterWidth(), 'box-sizing': 'content-box' }}
                    >
                      {index() + 1}
                    </span>

                    {/* Stderr gutter indicator: a 2 px bar on the hairline, no width of its own. */}
                    <div
                      class={`
                        w-0.5 -ml-0.5 flex-shrink-0
                        ${isError ? 'bg-red-500' : ''}
                      `}
                      aria-hidden="true"
                    />

                    {/* Line content */}
                    <span
                      class={`
                        flex-1 pl-1.5 pr-2 py-0.5 font-mono whitespace-pre
                        ${isError ? 'text-status-error' : 'text-secondary'}
                      `}
                    >
                      {(() => {
                        const lineSpans = spansForLine(
                          props.linkSpans,
                          lineOffsets()[index()] ?? 0,
                          line.length,
                        );
                        if (lineSpans.length === 0) {
                          return line || '\u00A0';
                        }
                        return (
                          <LinkifiedText
                            text={line}
                            spans={lineSpans}
                            {...(props.onOpenFileLink
                              ? { onOpenFileLink: props.onOpenFileLink }
                              : {})}
                          />
                        );
                      })()}
                    </span>
                  </div>
                );
              }}
            </For>
          </pre>
        </div>

        {/* Show more/less button */}
        <Show when={hasMore()}>
          <button
            onClick={() => setIsExpanded(!isExpanded())}
            class={`
              w-full py-1.5
              text-xs text-muted
              hover:text-primary hover:bg-surface-overlay/50
              border-t border-bdr
              transition-colors duration-200
            `}
            data-testid="output-expand-button"
          >
            {isExpanded()
              ? `Show less (${lines().length} lines)`
              : `Show more (${lines().length - 10} more lines)`}
          </button>
        </Show>
      </div>

      {/* Output size indicator with tooltip (M14) and inspect button (M12) */}
      <OutputSizeIndicator
        output={props.output}
        lineCount={lines().length}
        {...(props.onInspect ? { onInspect: props.onInspect } : {})}
      />
    </div>
  );
}

/**
 * Output size indicator with detailed tooltip.
 * Shows bytes, lines, and estimated tokens on hover (M14).
 */
function OutputSizeIndicator(props: {
  output: string;
  lineCount: number;
  onInspect?: () => void;
}): JSX.Element {
  const bytes = () => new TextEncoder().encode(props.output).length;

  // Estimate tokens (rough approximation: ~4 characters per token on average)
  const estimatedTokens = () => Math.ceil(props.output.length / 4);

  // Format the tooltip content with detailed breakdown
  const tooltipContent = () => (
    <div class="space-y-1 font-mono text-xs">
      <div class="flex justify-between gap-4">
        <span class="text-secondary">Bytes:</span>
        <span class="text-primary">{bytes().toLocaleString()}</span>
      </div>
      <div class="flex justify-between gap-4">
        <span class="text-secondary">Lines:</span>
        <span class="text-primary">{props.lineCount.toLocaleString()}</span>
      </div>
      <div class="flex justify-between gap-4">
        <span class="text-secondary">Est. Tokens:</span>
        <span class="text-primary">~{estimatedTokens().toLocaleString()}</span>
      </div>
      <div class="flex justify-between gap-4">
        <span class="text-secondary">Characters:</span>
        <span class="text-primary">{props.output.length.toLocaleString()}</span>
      </div>
    </div>
  );

  return (
    <div class="mt-1 flex items-center justify-end gap-2" data-testid="output-size-indicator">
      <Show when={props.onInspect}>
        <button
          onClick={() => props.onInspect?.()}
          class={`
            inline-flex items-center gap-1
            px-2 py-0.5 rounded
            text-xs text-secondary
            bg-surface-hover border border-bdr
            hover:bg-surface-hover hover:text-primary
            transition-colors duration-200
          `}
          title="Inspect full output"
          data-testid="inspect-output-button"
        >
          <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
            />
          </svg>
          <span>Inspect</span>
        </button>
      </Show>
      <Tooltip content={tooltipContent()} position="top">
        <span
          class="
            text-xs text-muted
            hover:text-secondary
            cursor-help
            transition-colors duration-200
          "
          data-testid="output-size-summary"
        >
          {formatBytes(bytes())} • {props.lineCount} lines
        </span>
      </Tooltip>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * RanCard component for rendering command execution events.
 *
 * Features:
 * - Per-segment exit code coloring
 * - Output size indicators
 * - Command syntax highlighting
 * - Stderr gutter indicator
 * - Stop button for running commands
 */
export function RanCard(props: RanCardProps): JSX.Element {
  // M12: Modal state for output inspection
  const [isModalOpen, setIsModalOpen] = createSignal(false);

  // Convert raw output string to OutputLine[] for the inspection modal
  const outputLines = (): OutputLine[] => {
    if (!props.output) return [];
    return props.output.split('\n').map(line => ({
      content: line,
      isStderr: isStderrLine(line),
    }));
  };

  // Handle copy
  const handleCopy = () => {
    const lines: string[] = [];
    lines.push(`$ ${props.command}`);
    if (props.output) {
      lines.push(props.output);
    }
    if (props.exitCode !== undefined) {
      lines.push(`Exit code: ${props.exitCode}`);
    }
    void navigator.clipboard.writeText(lines.join('\n'));
  };

  // Generate title
  const title = () => {
    if (props.isRunning) {
      return `Running: ${props.command}`;
    }
    return props.command;
  };

  return (
    <ActivityCard
      index={props.index}
      type="ran"
      title={title()}
      titleInBody
      senderName={props.senderName}
      senderTitle={props.senderTitle}
      actionLabel={
        props.pipelineStages
          ? `ran ${(props.command.split('|')[0] ?? '').trim().split(' ')[0]}...`
          : props.command
      }
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
      onExpand={() => {}}
    >
      <div data-testid="ran-card-content">
        {/* Unified command display with inline status and stop button */}
        <CommandLine
          command={props.command}
          {...(props.pipelineStages ? { pipelineStages: props.pipelineStages } : {})}
          {...(props.exitCode !== undefined ? { exitCode: props.exitCode } : {})}
          {...(props.isRunning !== undefined ? { isRunning: props.isRunning } : {})}
          {...(props.onStop ? { onStop: props.onStop } : {})}
        />

        {/* Output display */}
        <Show when={props.output}>
          <OutputDisplay
            output={props.output!}
            onInspect={() => setIsModalOpen(true)}
            {...(props.linkSpans ? { linkSpans: props.linkSpans } : {})}
            {...(props.onOpenFileLink ? { onOpenFileLink: props.onOpenFileLink } : {})}
          />
        </Show>

        {/* M12: Output inspection modal */}
        <Show when={props.output}>
          <OutputInspectionModal
            isOpen={isModalOpen()}
            onClose={() => setIsModalOpen(false)}
            command={props.command}
            lines={outputLines()}
            totalBytes={new TextEncoder().encode(props.output!).length}
            exitCode={props.exitCode ?? 0}
          />
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default RanCard;

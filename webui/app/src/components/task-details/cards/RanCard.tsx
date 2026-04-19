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

import { ActivityCard } from '../ActivityCard';
import { OutputInspectionModal, type OutputLine } from '../OutputInspectionModal';
import { Tooltip } from '~/components/common/Tooltip';
import { highlightCommand } from '~/utils/commandSyntaxHighlight';

// =============================================================================
// Types
// =============================================================================

/**
 * Pipeline stage information for multi-command pipelines.
 */
export interface PipelineStage {
  /** The command for this stage */
  command: string;
  /** Exit code (null if skipped or running) */
  exitCode: number | null;
  /** Output size in bytes */
  outputBytes: number;
  /** Whether this stage was skipped due to prior failure */
  skipped: boolean;
}

/**
 * Props for the RanCard component.
 */
export interface RanCardProps {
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
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Formats byte size to human-readable string.
 *
 * @param bytes - Size in bytes
 * @returns Human-readable size string (e.g., "12KB", "3.2MB")
 */
function formatBytes(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes}B`;
  }
  if (bytes < 1024 * 1024) {
    return `${(bytes / 1024).toFixed(1)}KB`;
  }
  return `${(bytes / (1024 * 1024)).toFixed(1)}MB`;
}

/**
 * Gets the status color class based on exit code.
 *
 * @param exitCode - The exit code (null for skipped/running)
 * @param skipped - Whether the command was skipped
 * @returns Tailwind color class
 */
function getStatusColor(exitCode: number | null, skipped = false): string {
  if (skipped) {
    return 'text-muted bg-surface-hover/50 border-default';
  }
  if (exitCode === null) {
    return 'text-cyan-400 bg-cyan-500/10 border-cyan-600 animate-pulse';
  }
  if (exitCode === 0) {
    return 'text-status-success bg-status-success/10 border-green-600';
  }
  return 'text-status-error bg-status-error/10 border-red-600';
}

/**
 * Gets the exit code badge color.
 *
 * @param exitCode - The exit code
 * @returns Tailwind color class for the badge
 */
function getExitCodeBadgeColor(exitCode: number | undefined): string {
  if (exitCode === undefined) {
    return 'bg-cyan-500/20 text-brand-primary border-cyan-500/30';
  }
  if (exitCode === 0) {
    return 'bg-status-success/20 text-status-success border-green-500/30';
  }
  return 'bg-status-error/20 text-status-error border-red-500/30';
}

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
 * Pipeline visualization for multi-command pipelines.
 */
function PipelineVisualization(props: { stages: PipelineStage[] }): JSX.Element {
  return (
    <div class="flex flex-wrap items-center gap-1 mb-3" data-testid="pipeline-visualization">
      <For each={props.stages}>
        {(stage, index) => (
          <>
            {/* Pipe symbol between stages */}
            <Show when={index() > 0}>
              <span class="text-muted mx-1">|</span>
            </Show>

            {/* Stage badge */}
            <div
              class={`
                inline-flex items-center gap-1.5
                px-2 py-1 rounded-md
                text-xs font-mono
                border
                ${getStatusColor(stage.exitCode, stage.skipped)}
              `}
              title={
                stage.skipped
                  ? 'Skipped (previous command failed)'
                  : stage.exitCode === null
                    ? 'Running...'
                    : `Exit code: ${stage.exitCode}`
              }
              data-testid={`pipeline-stage-${index()}`}
            >
              {/* Command (truncated) */}
              <span class="truncate max-w-[120px]">{stage.command}</span>

              {/* Output size */}
              <Show when={stage.outputBytes > 0}>
                <span class="text-muted text-[10px]">({formatBytes(stage.outputBytes)})</span>
              </Show>

              {/* Exit code indicator */}
              <Show when={stage.exitCode !== null && !stage.skipped}>
                <span
                  class={`
                    w-4 h-4 flex items-center justify-center
                    rounded-full text-[10px] font-bold
                    ${stage.exitCode === 0 ? 'bg-status-success/30' : 'bg-status-error/30'}
                  `}
                >
                  {stage.exitCode === 0 ? '✓' : stage.exitCode}
                </span>
              </Show>

              {/* Skipped indicator */}
              <Show when={stage.skipped}>
                <span class="text-muted">—</span>
              </Show>
            </div>
          </>
        )}
      </For>
    </div>
  );
}

/**
 * Command display with enhanced syntax highlighting.
 *
 * Uses the commandSyntaxHighlight utility for comprehensive highlighting of:
 * - Command names (cyan)
 * - Flags and options (yellow)
 * - Quoted strings (green)
 * - File paths (blue)
 * - Shell operators (purple)
 * - Environment variables (orange)
 * - Redirections (pink)
 */
function CommandDisplay(props: { command: string }): JSX.Element {
  return (
    <div
      class="font-mono text-sm bg-surface-page rounded-md px-3 py-2 border border-default overflow-x-auto"
      data-testid="command-display"
    >
      <span class="text-muted mr-2 select-none">$</span>
      {highlightCommand(props.command)}
    </div>
  );
}

/**
 * Output display with stderr gutter indicator.
 */
function OutputDisplay(props: { output: string; onInspect?: () => void }): JSX.Element {
  const [isExpanded, setIsExpanded] = createSignal(false);
  const lines = () => props.output.split('\n');
  const visibleLines = () => (isExpanded() ? lines() : lines().slice(0, 10));
  const hasMore = () => lines().length > 10;

  return (
    <div class="mt-2" data-testid="output-display">
      <div class="bg-surface-page rounded-md border border-default overflow-hidden">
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
                    {/* Line number gutter */}
                    <span
                      class={`
                        w-10 flex-shrink-0 text-right pr-2 py-0.5
                        text-muted select-none border-r
                        ${isError ? 'border-red-500/50 bg-red-950/30' : 'border-default'}
                      `}
                    >
                      {index() + 1}
                    </span>

                    {/* Stderr gutter indicator */}
                    <div
                      class={`
                        w-1 flex-shrink-0
                        ${isError ? 'bg-red-500' : ''}
                      `}
                      aria-hidden="true"
                    />

                    {/* Line content */}
                    <span
                      class={`
                        flex-1 px-2 py-0.5 font-mono whitespace-pre
                        ${isError ? 'text-status-error' : 'text-secondary'}
                      `}
                    >
                      {line || '\u00A0'}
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
              border-t border-default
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
            bg-surface-hover border border-default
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
      type="ran"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
      onExpand={() => {}}
    >
      <div data-testid="ran-card-content">
        {/* Pipeline visualization (if multi-stage) */}
        <Show when={props.pipelineStages && props.pipelineStages.length > 1}>
          <PipelineVisualization stages={props.pipelineStages!} />
        </Show>

        {/* Command display */}
        <CommandDisplay command={props.command} />

        {/* Exit code / Running status */}
        <div class="flex items-center justify-between mt-2">
          <div class="flex items-center gap-2">
            {/* Exit code badge */}
            <span
              class={`
                inline-flex items-center gap-1
                px-2 py-0.5 rounded border
                text-xs font-mono
                ${getExitCodeBadgeColor(props.exitCode)}
              `}
              data-testid="exit-code-badge"
            >
              <Show
                when={props.exitCode !== undefined}
                fallback={
                  <>
                    <span class="w-2 h-2 rounded-full bg-cyan-400 animate-pulse" />
                    <span>Running</span>
                  </>
                }
              >
                <span>exit {props.exitCode}</span>
                <Show when={props.exitCode === 0}>
                  <span class="text-status-success">✓</span>
                </Show>
                <Show when={props.exitCode !== 0}>
                  <span class="text-status-error">✗</span>
                </Show>
              </Show>
            </span>
          </div>

          {/* Stop button for running commands */}
          <Show when={props.isRunning && props.onStop}>
            <button
              onClick={e => {
                e.stopPropagation();
                props.onStop?.();
              }}
              class={`
                inline-flex items-center gap-1
                px-2 py-1 rounded
                text-xs font-medium
                bg-red-500/20 text-red-400 border border-red-500/30
                hover:bg-red-500/30 hover:border-red-500/50
                transition-colors duration-200
              `}
              title="Stop command"
              aria-label="Stop running command"
              data-testid="stop-button"
            >
              <span>⏹</span>
              <span>Stop</span>
            </button>
          </Show>
        </div>

        {/* Output display */}
        <Show when={props.output}>
          <OutputDisplay output={props.output!} onInspect={() => setIsModalOpen(true)} />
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

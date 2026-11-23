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

import { createMemo, createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';
import { OutputInspectionModal, type OutputLine } from '../OutputInspectionModal.js';
import { Tooltip } from '../../common/Tooltip/index.js';
import { LinkifiedText, type OpenFileLinkHandler } from '../LinkifiedText.js';
import { SPAN_ACTIVITY, type LinkSpan } from '../../../lib/hit-test.js';
import {
  tokenizeCommand,
  renderTokens,
  type Token,
} from '../../../utils/commandSyntaxHighlight.js';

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
  /**
   * The operator before this stage (`null` for the first). When the stages
   * after the first all carry one, the command line is drawn from the stages
   * (so `&&`, `||` and `;` chains keep their operators) instead of splitting
   * the command on `|`. Optional, additive.
   */
  op?: PipelineOperator | null;
  /** Overrides the status derived from `exitCode` / `skipped` (`unknown`: not reported). */
  status?: PipelineStageStatus;
  /** Lines this stage wrote (the byte counter's tooltip). */
  outputLines?: number;
  /** What this stage wrote is binary (the counter carries `data-pipe-binary`). */
  outputBinary?: boolean;
}

/** A shell operator between two stages. */
export type PipelineOperator = '|' | '&&' | '||' | ';';

/** A stage's status as the command line colours its command name. */
export type PipelineStageStatus = 'success' | 'failure' | 'skipped' | 'running' | 'unknown';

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
 * A pipe's byte counter label, the TUI PRD's grammar: `213B`, `1.2K`, `3.4M`
 * (inside doubled pipes: `|1.2K|`).
 */
function formatPipeCount(bytes: number): string {
  if (bytes < 1024) return `${bytes}B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)}K`;
  return `${(bytes / (1024 * 1024)).toFixed(1)}M`;
}

/** Status → the command name's colour class (the running pulse stops under reduced motion). */
const STATUS_CLASS: Record<PipelineStageStatus, string> = {
  success: 'text-status-success',
  failure: 'text-status-error',
  skipped: 'text-muted',
  running: 'text-cyan-400 animate-pulse motion-reduce:animate-none',
  unknown: 'text-primary',
};

/** Status → the `data-stage-status` value on a command name. */
const STATUS_ATTR: Record<PipelineStageStatus, string> = {
  success: 'ok',
  failure: 'failed',
  skipped: 'skipped',
  running: 'running',
  unknown: 'unknown',
};

/** A stage's status: its own `status`, else from `skipped` / `exitCode`. */
function stageStatus(stage: PipelineStage): PipelineStageStatus {
  if (stage.status) return stage.status;
  if (stage.skipped) return 'skipped';
  if (stage.exitCode === null) return 'running';
  return stage.exitCode === 0 ? 'success' : 'failure';
}

/** A stage's status in words (the command name's accessible name and tooltip). */
function stageWords(stage: PipelineStage): string {
  switch (stageStatus(stage)) {
    case 'success':
      return 'exit 0';
    case 'failure':
      return `exit ${stage.exitCode ?? '?'}`;
    case 'skipped':
      return 'not executed';
    case 'running':
      return 'running';
    default:
      return 'status not reported';
  }
}

/** The byte counter's tooltip: bytes, estimated tokens and lines (TUI PRD). */
function pipeTooltip(stage: PipelineStage): string {
  const n = stage.outputBytes;
  return [
    `${n.toLocaleString('en-US')} bytes`,
    `~${Math.ceil(n / 4).toLocaleString('en-US')} tokens`,
    stage.outputBinary
      ? 'binary'
      : stage.outputLines !== undefined
        ? `${stage.outputLines.toLocaleString('en-US')} line${stage.outputLines === 1 ? '' : 's'}`
        : '',
  ]
    .filter(Boolean)
    .join(' · ');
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
 * Renders tokens for a single command segment, overriding the color of the
 * command name token with a status-based color. With `nameButton`, the
 * command name is a button (it opens that stage's details).
 */
function renderSegmentTokens(
  tokens: Token[],
  statusColor: string,
  nameButton?: (name: string) => JSX.Element,
): JSX.Element {
  return (
    <>
      {tokens.map(token => {
        if (token.type === 'command') {
          if (nameButton) return nameButton(token.value);
          return (
            <span class={`${statusColor} font-semibold`} data-token-type="command">
              {token.value}
            </span>
          );
        }
        // For non-command tokens, use standard rendering
        return renderTokens([token]);
      })}
    </>
  );
}

/** Props of the unified command line (RanCard's, exported for other feeds). */
export interface PipelineCommandDisplayProps {
  command: string;
  pipelineStages?: PipelineStage[];
  exitCode?: number;
  isRunning?: boolean;
  onStop?: () => void;
  /** Makes each command name a button: called with its stage index. */
  onCommandClick?: (stageIndex: number) => void;
  /**
   * Makes each byte counter a button: called with the index of the stage
   * whose output flowed through that pipe.
   */
  onBytesClick?: (stageIndex: number) => void;
  /** The stage whose details are open (its command name is `aria-expanded`). */
  expandedStage?: number | null | undefined;
  /** `card` (default): RanCard's boxed line. `inline`: no box, for a feed row's header. */
  variant?: 'card' | 'inline';
  /** Draw the `$` prompt (default true). */
  prompt?: boolean;
  /** Extra classes on the root. */
  class?: string;
  /** Inline after the command (and its stop button): e.g. a short status cue. */
  trailing?: JSX.Element;
}

/** Shared classes of the line's buttons: a 24 px target that does not grow the line box. */
const LINE_BUTTON =
  'inline-block -my-[3px] py-[3px] rounded-sm cursor-pointer focus-visible:outline focus-visible:outline-2 focus-visible:outline-brand-primary';

/**
 * Unified command display that merges pipeline visualization, syntax
 * highlighting, and exit status into a single line (Agent-Activity-TUI-PRD
 * "Unified Command Display"):
 *
 * - Pipeline commands: each command name colored by its stage status,
 *   the bytes that flowed through each pipe inline between doubled pipes
 *   (`cmd1 |1.2KB| cmd2`; tooltip: bytes, tokens, lines).
 * - Simple commands: command name colored by overall exit code.
 * - Running state: pulsing dot before the prompt.
 * - Stop button inlined after the command.
 * - Optional: command names and counters as buttons (`onCommandClick`,
 *   `onBytesClick`), `&&` / `||` / `;` chains drawn from the stages' `op`,
 *   multi-line commands kept as written.
 */
export function PipelineCommandDisplay(props: PipelineCommandDisplayProps): JSX.Element {
  const stages = () => props.pipelineStages ?? [];
  /** The stages carry their operators: draw the line from them (chains, multi-line). */
  const fromStages = () => stages().length > 1 && stages().every((s, i) => i === 0 || !!s.op);
  /** The command as written around the stages: the text before each stage, and after the last. */
  const layout = createMemo(() => {
    if (!fromStages()) return null;
    const gaps: string[] = [];
    let at = 0;
    for (const [i, stage] of stages().entries()) {
      const pos = props.command.indexOf(stage.command, at);
      if (pos < 0) {
        // Not found as written: join the stages with their operators.
        return {
          gaps: stages().map((s, k) => (k === 0 ? '' : ` ${s.op} `)),
          tail: '',
        };
      }
      gaps[i] = props.command.slice(at, pos);
      at = pos + stage.command.length;
    }
    return { gaps, tail: props.command.slice(at) };
  });

  const nameButton = (i: number) => {
    const stage = stages()[i];
    if (!props.onCommandClick || !stage) return undefined;
    const status = stageStatus(stage);
    return (name: string) => (
      <button
        type="button"
        class={`${STATUS_CLASS[status]} font-semibold ${LINE_BUTTON} px-0.5 -mx-0.5 hover:bg-surface-hover ${
          props.expandedStage === i ? 'bg-surface-hover' : ''
        }`}
        data-token-type="command"
        data-pipe-stage={i}
        data-stage-status={STATUS_ATTR[status]}
        aria-expanded={props.expandedStage === i}
        aria-label={`${stage.command}: ${stageWords(stage)}. Show details`}
        title={`Stage ${i + 1}: ${stageWords(stage)}`}
        onClick={e => {
          e.stopPropagation();
          props.onCommandClick?.(i);
        }}
      >
        {name}
      </button>
    );
  };

  /** `|1.2K|`: the bytes stage `i` wrote into the pipe, between doubled pipes. */
  const counter = (i: number) => {
    const stage = stages()[i]!;
    const label = formatPipeCount(stage.outputBytes);
    const common = {
      'data-pipe-bytes': i,
      'data-pipe-binary': stage.outputBinary ? '' : undefined,
      title: pipeTooltip(stage),
    };
    return (
      <span class="whitespace-nowrap text-purple-400 font-medium">
        |
        <Show
          when={props.onBytesClick}
          fallback={
            <span {...common} class="text-[11px] font-normal select-none">
              {label}
            </span>
          }
        >
          <button
            type="button"
            {...common}
            class={`text-[11px] font-normal hover:underline ${LINE_BUTTON}`}
            aria-label={`Pipe after ${stage.command}: ${pipeTooltip(stage)}. Inspect the bytes`}
            onClick={e => {
              e.stopPropagation();
              props.onBytesClick?.(i);
            }}
          >
            {label}
          </button>
        </Show>
        |
      </span>
    );
  };

  /** The text between stage `i - 1` and stage `i`: around its operator. */
  const split = (i: number, text: string) => {
    const op = stages()[i]?.op ?? '|';
    const at = text.indexOf(op);
    if (at < 0) return { before: text, op: '', after: '' };
    return { before: text.slice(0, at), op, after: text.slice(at + op.length) };
  };

  /** A pipe ends the segment before it: its counter if bytes flowed, else a plain `|`. */
  const pipe = (i: number) =>
    stages()[i - 1]?.outputBytes ? (
      counter(i - 1)
    ) : (
      <span class="text-purple-400 font-medium">|</span>
    );

  const inline = () => props.variant === 'inline';
  /** Inline after the command: the quiet stop button (inline variant) and `trailing`. */
  const inlineExtras = () => (
    <>
      <Show when={inline()}>{stopButton()}</Show>
      {props.trailing}
    </>
  );
  /** In stage mode the extras ride in the last segment, so they never wrap alone. */
  const extrasInLastSegment = () => {
    const shape = layout();
    return (
      !!shape && !!props.pipelineStages && props.pipelineStages.length > 1 && !shape.tail.trim()
    );
  };
  const stopButton = () => (
    <Show when={props.isRunning && props.onStop}>
      <Show
        when={inline()}
        fallback={
          <button
            onClick={e => {
              e.stopPropagation();
              props.onStop?.();
            }}
            class={`
              flex-shrink-0 inline-flex items-center gap-1
              px-2 py-0.5 rounded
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
        }
      >
        {/* The TUI PRD's quiet ■: dim error at rest, error on hover. */}
        <button
          type="button"
          onClick={e => {
            e.stopPropagation();
            props.onStop?.();
          }}
          class={`ml-1.5 px-1 text-red-400/60 hover:text-red-500 transition-colors duration-200 ${LINE_BUTTON}`}
          title="Stop command"
          aria-label="Stop running command"
          data-testid="stop-button"
        >
          ■
        </button>
      </Show>
    </Show>
  );
  return (
    <div
      class={`font-mono ${
        inline()
          ? 'text-sm min-w-0 flex items-start gap-2'
          : 'text-sm bg-surface-page/50 rounded px-3 py-2 overflow-x-auto flex items-center gap-2'
      } ${props.class ?? ''}`}
      data-testid="command-display"
    >
      <div
        class={`flex-1 min-w-0 ${fromStages() ? 'whitespace-pre-wrap [overflow-wrap:break-word]' : ''}`}
      >
        {/* Running indicator or prompt */}
        <Show when={props.prompt !== false}>
          <Show
            when={props.isRunning}
            fallback={<span class="text-muted mr-2 select-none">$</span>}
          >
            <span class="inline-flex items-center mr-2 select-none">
              <span class="w-1.5 h-1.5 rounded-full bg-cyan-400 animate-pulse motion-reduce:animate-none mr-1" />
              <span class="text-muted">$</span>
            </span>
          </Show>
        </Show>

        {/* Command rendering */}
        <Show
          when={props.pipelineStages && props.pipelineStages.length > 1}
          fallback={(() => {
            // Simple (non-pipeline) command: color the command name by exitCode
            const tokens = tokenizeCommand(props.command);
            const statusColor =
              props.exitCode === undefined
                ? 'text-brand-primary animate-pulse motion-reduce:animate-none'
                : props.exitCode === 0
                  ? 'text-status-success'
                  : 'text-status-error';
            return renderSegmentTokens(tokens, statusColor);
          })()}
        >
          <Show
            when={layout()}
            fallback={(() => {
              // Pipeline command: split by pipe, match each segment to its stage
              const segments = props.command.split('|');

              return segments.map((segment, i) => {
                const trimmed = segment.trim();
                const stage = stages()[i];
                const statusColor = stage ? STATUS_CLASS[stageStatus(stage)] : 'text-muted';
                const tokens = tokenizeCommand(trimmed);

                // Preserve leading whitespace from original segment
                const leadingWs = segment.match(/^\s*/)?.[0] ?? '';

                return (
                  <>
                    {/* Pipe with the byte counter between doubled pipes */}
                    <Show when={i > 0}>
                      <Show
                        when={stages()[i - 1]?.outputBytes}
                        fallback={<span class="text-purple-400 font-medium">{leadingWs}| </span>}
                      >
                        <span>{leadingWs}</span>
                        {counter(i - 1)}
                        <span> </span>
                      </Show>
                    </Show>

                    {/* Segment tokens with status-colored command name */}
                    <Show when={i === 0}>
                      <span>{leadingWs}</span>
                    </Show>
                    {renderSegmentTokens(tokens, statusColor, nameButton(i))}
                  </>
                );
              });
            })()}
          >
            {shape => (
              <>
                <For each={stages()}>
                  {(stage, i) => {
                    // The line breaks only between segments: a pipe (and its
                    // counter) ends the segment before it; `&&`, `||` and `;`
                    // start the segment after them.
                    const here = i() === 0 ? null : split(i(), shape().gaps[i()] ?? '');
                    const next = () => {
                      const k = i() + 1;
                      return k < stages().length ? split(k, shape().gaps[k] ?? '') : null;
                    };
                    const leadsOp = here !== null && here.op !== '' && here.op !== '|';
                    return (
                      <>
                        {here === null
                          ? shape().gaps[0]
                          : here.op === '|' || here.op === ''
                            ? here.op === ''
                              ? here.before
                              : here.after
                            : here.before}
                        <span data-pipe-segment={i()}>
                          <Show when={leadsOp}>
                            <span class="text-purple-400 font-medium">{here!.op}</span>
                            {here!.after}
                          </Show>
                          {renderSegmentTokens(
                            tokenizeCommand(stage.command),
                            STATUS_CLASS[stageStatus(stage)],
                            nameButton(i()),
                          )}
                          <Show when={next()?.op === '|'}>
                            {next()!.before}
                            {pipe(i() + 1)}
                          </Show>
                          {/* The stop button and the cue keep with the last stage. */}
                          <Show when={i() === stages().length - 1 && !shape().tail.trim()}>
                            {inlineExtras()}
                          </Show>
                        </span>
                      </>
                    );
                  }}
                </For>
                {shape().tail}
              </>
            )}
          </Show>
        </Show>
        <Show when={!extrasInLastSegment()}>{inlineExtras()}</Show>
      </div>

      {/* Inline stop button (card: at the line's end; inline: after the command) */}
      <Show when={!inline()}>{stopButton()}</Show>
    </div>
  );
}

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
                    {/* Line number gutter */}
                    <span
                      class={`
                        w-10 flex-shrink-0 text-right pr-2 py-0.5
                        text-muted select-none border-r
                        ${isError ? 'border-red-500/50 bg-red-950/30' : 'border-bdr'}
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
        <PipelineCommandDisplay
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

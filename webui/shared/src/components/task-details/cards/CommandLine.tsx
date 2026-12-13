/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * THE command line of the activity feed (Agent-Activity-TUI-PRD "Unified
 * Command Display"; WebUI-PRD RAN card; activity-feed-gui.md FST-B-32/33). Every
 * surface that draws a shell command — RanCard, the chat prototype, any
 * story — draws it through `CommandLine`; byte counts come from
 * `formatBytes` (lib/pipe-bytes.ts). A guard test
 * (webui/app/src/__tests__/one-pipeline-renderer.test.ts) fails on a second
 * implementation.
 *
 *  - The command once, syntax-highlighted, each command name in its stage's
 *    status colour (success, failure, not executed, running with a pulse).
 *  - After each `|` (drawn normally, in the operator colour) the bytes that
 *    flowed through it as a dim inlay hint (`rg … | ~2.1 KB sort`: smaller,
 *    secondary text on a faint tint, no border), then the next command with
 *    normal spacing. The hint is a button: `onBytesClick`, else the Output
 *    Inspection Modal on the pipe's captured bytes (`outputCapture`); its
 *    tooltip gives exact bytes, tokens and lines. `data-pipe-bytes=<i>` (the
 *    stage that wrote them) and `data-pipe-binary`.
 *  - Command names as buttons (`onCommandClick`, `data-pipe-stage`,
 *    `data-stage-status`, `aria-expanded` from `expandedStage`).
 *  - `&&` / `||` / `;` chains drawn from the stages' `op`, multi-line
 *    commands kept as written; the line breaks between segments only.
 *  - The stop button for a running command (`onStop`).
 *
 * Colours are the `--cmd-*` tokens (app.css), AA in both themes.
 */

import { createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import { format, t } from '../../../l10n';
import { OutputInspectionModal } from '../OutputInspectionModal.js';
import {
  countLines,
  exactBytes,
  formatBytes,
  isTextBytes,
  pipeBytesTitle,
} from '../../../lib/pipe-bytes.js';
import {
  tokenizeCommand,
  renderTokens,
  type Token,
} from '../../../utils/commandSyntaxHighlight.js';

// =============================================================================
// Types
// =============================================================================

/** A shell operator between two stages. */
export type PipelineOperator = '|' | '&&' | '||' | ';';

/** A stage's status as the command line colours its command name. */
export type PipelineStageStatus = 'success' | 'failure' | 'skipped' | 'running' | 'unknown';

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
  /**
   * The bytes this stage wrote into the pipe, when captured: the built-in
   * inspector shows them (text, or hex | ASCII when binary).
   */
  outputCapture?: Uint8Array;
}

/** Props of the command line. */
export interface CommandLineProps {
  command: string;
  pipelineStages?: PipelineStage[];
  exitCode?: number;
  /** A single command's status, instead of the one `exitCode` implies. */
  status?: PipelineStageStatus;
  isRunning?: boolean;
  onStop?: () => void;
  /** Makes each command name a button: called with its stage index. */
  onCommandClick?: (stageIndex: number) => void;
  /**
   * A byte counter's click, with the index of the stage whose output flowed
   * through that pipe. Without it a click opens the Output Inspection Modal
   * on the stage's `outputCapture`.
   */
  onBytesClick?: (stageIndex: number) => void;
  /** The stage whose details are open (its command name is `aria-expanded`). */
  expandedStage?: number | null | undefined;
  /** `card` (default): RanCard's boxed line. `inline`: no box, for a feed row's header. */
  variant?: 'card' | 'inline';
  /** Draw the `$` prompt (default true). */
  prompt?: boolean;
  /** Extension classes on the root. */
  class?: string;
  /** Inline after the command (and its stop button): e.g. a short status cue. */
  trailing?: JSX.Element;
}

// =============================================================================
// Statuses
// =============================================================================

/** Status → the command name's colour class (the running pulse stops under reduced motion). */
const STATUS_CLASS: Record<PipelineStageStatus, string> = {
  success: 'text-cmd-ok',
  failure: 'text-cmd-fail',
  skipped: 'text-cmd-skipped',
  running: 'text-cmd-running animate-pulse motion-reduce:animate-none',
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
export function stageStatus(stage: PipelineStage): PipelineStageStatus {
  if (stage.status) return stage.status;
  if (stage.skipped) return 'skipped';
  if (stage.exitCode === null) return 'running';
  return stage.exitCode === 0 ? 'success' : 'failure';
}

/** A stage's status in words (the command name's accessible name and tooltip). */
export function stageWords(
  stage: Pick<PipelineStage, 'exitCode'> & { status: PipelineStageStatus },
): string {
  switch (stage.status) {
    case 'success':
      return format(t({ comment: 'A command stage that exited with status 0' })`exit 0`);
    case 'failure': {
      // Pre-formatted: an exit status is a code, never a grouped number.
      const code = String(stage.exitCode ?? '?');
      return format(
        t({
          comment: 'code: the exit status of a failed command stage, or ? when unknown',
        })`exit ${code}`,
      );
    }
    case 'skipped':
      return format(t({ ctx: 'command stage' })`not executed`);
    case 'running':
      return format(t({ ctx: 'command stage' })`running`);
    default:
      return format(t({ ctx: 'command stage' })`status not reported`);
  }
}

/** The pipe counter's tooltip: bytes, estimated tokens, lines (TUI PRD). */
function pipeTooltip(stage: PipelineStage): string {
  return pipeBytesTitle({
    bytes: stage.outputBytes,
    lines: stage.outputLines,
    binary: stage.outputBinary,
  });
}

/** The operator's classes (`|`, `&&`, `||`, `;`). */
const OP_CLASS = 'text-cmd-op font-medium';

/** Shared classes of the line's buttons: a 24 px target that does not grow the line box. */
const LINE_BUTTON = 'inline-block -my-[3px] py-[3px] rounded-sm cursor-pointer focus-ring';

/**
 * Tokens of one stage, the command name in the status colour; with
 * `nameButton`, the command name is a button (it opens that stage's details).
 */
function renderSegmentTokens(
  tokens: Token[],
  status: PipelineStageStatus,
  nameButton?: (name: string) => JSX.Element,
): JSX.Element {
  return (
    <>
      {tokens.map(token => {
        if (token.type === 'command') {
          if (nameButton) return nameButton(token.value);
          return (
            <span
              class={`${STATUS_CLASS[status]} font-semibold`}
              data-token-type="command"
              data-stage-status={STATUS_ATTR[status]}
            >
              {token.value}
            </span>
          );
        }
        return renderTokens([token]);
      })}
    </>
  );
}

// =============================================================================
// The line
// =============================================================================

export function CommandLine(props: CommandLineProps): JSX.Element {
  const stages = () => props.pipelineStages ?? [];
  const [inspected, setInspected] = createSignal<number | null>(null);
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
    const words = stageWords({ exitCode: stage.exitCode, status });
    const command = stage.command;
    const state = words;
    const number = i + 1;
    const label = format(
      t({
        comment:
          'command: one command of a shell pipeline; state: its status, e.g. exit 0, running',
      })`${command}: ${state}. Show details`,
    );
    const tooltip = format(
      t({
        comment:
          'number: the position of the command in the pipeline (1, 2, ...); state: its status, e.g. exit 0',
      })`Stage ${number}: ${state}`,
    );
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
        aria-label={label}
        title={tooltip}
        onClick={e => {
          e.stopPropagation();
          props.onCommandClick?.(i);
        }}
      >
        {name}
      </button>
    );
  };

  /**
   * `| ~1.2 KB `: the pipe as an operator, then the bytes stage `i` wrote
   * into it as an inlay hint (FST-B-33), then the normal space. The pipe and
   * its hint never part at a line break.
   */
  const pipeWithBytes = (i: number) => {
    const stage = stages()[i]!;
    const pipeLabel = () => {
      const command = stage.command;
      const bytes = pipeTooltip(stage);
      return format(
        t({
          comment:
            'command: the pipeline command that wrote into the pipe; bytes: the bytes, tokens and lines that flowed',
        })`Pipe after ${command}: ${bytes}. Inspect the bytes`,
      );
    };
    return (
      <span class="whitespace-nowrap">
        <span class={OP_CLASS}>|</span>{' '}
        <button
          type="button"
          class="group/inlay inline-block -my-[4px] py-[4px] rounded-sm cursor-pointer text-[11px] leading-4 align-[1px] font-normal text-cmd-inlay hover:text-primary select-none focus-ring"
          data-pipe-bytes={i}
          data-pipe-binary={stage.outputBinary ? '' : undefined}
          title={pipeTooltip(stage)}
          aria-label={pipeLabel()}
          onClick={e => {
            e.stopPropagation();
            if (props.onBytesClick) props.onBytesClick(i);
            else setInspected(i);
          }}
        >
          <span class="px-1 rounded-sm bg-cmd-inlay-bg group-hover/inlay:bg-surface-hover">
            {formatBytes(stage.outputBytes)}
          </span>
        </button>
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

  /** A pipe ends the segment before it: with its inlay counter if bytes flowed, else a plain `|`. */
  const pipe = (i: number) =>
    stages()[i - 1]?.outputBytes ? pipeWithBytes(i - 1) : <span class={OP_CLASS}>|</span>;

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
    return !!shape && stages().length > 1 && !shape.tail.trim();
  };
  const stopTitle = () => format(t`Stop command`);
  const stopLabel = () => format(t`Stop running command`);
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
              text-cmd-stop bg-cmd-stop-bg border border-cmd-stop-border
              hover:text-cmd-fail
              transition-colors duration-base
            `}
            title={stopTitle()}
            aria-label={stopLabel()}
            data-testid="stop-button"
          >
            <span>⏹</span>
            <span>{stopLabel()}</span>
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
          class={`ms-1.5 px-1 text-cmd-stop hover:text-cmd-fail transition-colors duration-base ${LINE_BUTTON}`}
          title={stopTitle()}
          aria-label={stopLabel()}
          data-testid="stop-button"
        >
          ■
        </button>
      </Show>
    </Show>
  );

  /** The single command's status: `status`, else running / exit code. */
  const simpleStatus = (): PipelineStageStatus =>
    props.status ??
    (props.isRunning || props.exitCode === undefined
      ? 'running'
      : props.exitCode === 0
        ? 'success'
        : 'failure');

  /** The pipe the inspector shows. */
  const open = () => {
    const i = inspected();
    if (i === null) return null;
    const stage = stages()[i];
    return stage ? { i, stage, next: stages()[i + 1] } : null;
  };

  return (
    <div
      // FST-B-46: the content code size (12.5 px), as output and diffs.
      class={`font-mono ${
        inline()
          ? 'text-(length:--content-code-size) min-w-0 flex items-start gap-2'
          : 'text-(length:--content-code-size) bg-surface-page/50 rounded px-3 py-2 overflow-x-auto flex items-center gap-2'
      } ${props.class ?? ''}`}
      data-testid="command-display"
    >
      {/* A command reads left to right in every locale. */}
      <div
        class={`flex-1 min-w-0 ${fromStages() ? 'whitespace-pre-wrap [overflow-wrap:break-word]' : ''}`}
        dir="ltr"
      >
        {/* Running indicator or prompt */}
        <Show when={props.prompt !== false}>
          <Show
            when={props.isRunning}
            fallback={<span class="text-muted me-2 select-none">$</span>}
          >
            <span class="inline-flex items-center me-2 select-none">
              <span class="w-1.5 h-1.5 rounded-full bg-cmd-running animate-pulse motion-reduce:animate-none me-1" />
              <span class="text-muted">$</span>
            </span>
          </Show>
        </Show>

        <Show
          when={stages().length > 1}
          fallback={renderSegmentTokens(tokenizeCommand(props.command), simpleStatus())}
        >
          <Show
            when={layout()}
            fallback={props.command.split('|').map((segment, i) => {
              // Pipeline command: split by pipe, match each segment to its stage.
              const stage = stages()[i];
              const leadingWs = segment.match(/^\s*/)?.[0] ?? '';
              return (
                <>
                  <Show when={i > 0}>
                    <span>{leadingWs}</span>
                    {pipe(i)}{' '}
                  </Show>
                  <Show when={i === 0}>
                    <span>{leadingWs}</span>
                  </Show>
                  {renderSegmentTokens(
                    tokenizeCommand(segment.trim()),
                    stage ? stageStatus(stage) : 'skipped',
                    nameButton(i),
                  )}
                </>
              );
            })}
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
                            <span class={OP_CLASS}>{here!.op}</span>
                            {here!.after}
                          </Show>
                          {renderSegmentTokens(
                            tokenizeCommand(stage.command),
                            stageStatus(stage),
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

      {/* A counter's click without `onBytesClick`: the pipe's bytes in the inspector. */}
      <Show when={open()}>
        {o => (
          <Portal>
            <OutputInspectionModal
              isOpen
              onClose={() => setInspected(null)}
              command={`${o().stage.command} | ${o().next?.command ?? ''}`.trim()}
              title={(() => {
                const command = o().stage.command;
                const size = formatBytes(o().stage.outputBytes);
                return format(
                  t({
                    comment:
                      'The pipe inspector title. command: the command that wrote into the pipe; size: e.g. ~2.1 KB',
                  })`after \`${command}\` · ${size}`,
                );
              })()}
              lines={
                o().stage.outputCapture
                  ? []
                  : [
                      {
                        content: (() => {
                          const bytes = exactBytes(o().stage.outputBytes);
                          return format(
                            t({
                              comment: 'bytes: an exact byte count, e.g. 2,148 bytes',
                            })`${bytes} flowed through this pipe; its contents were not captured.`,
                          );
                        })(),
                        isStderr: false,
                      },
                    ]
              }
              {...(o().stage.outputCapture ? { bytes: o().stage.outputCapture! } : {})}
              totalBytes={o().stage.outputBytes}
              exitCode={o().stage.exitCode}
            />
          </Portal>
        )}
      </Show>
    </div>
  );
}

/** RanCard's historical name for the command line. */
export const PipelineCommandDisplay = CommandLine;
/** RanCard's historical name for the props. */
export type PipelineCommandDisplayProps = CommandLineProps;

/**
 * A stage's facts from captured bytes (operators, statuses as given): the
 * `PipelineStage` a feed passes, with lines / binary derived from the
 * capture. A helper for feeds that hold captures (the chat prototype).
 */
export function stageFromCapture(
  stage: Omit<PipelineStage, 'outputLines' | 'outputBinary' | 'outputCapture'>,
  capture: Uint8Array | undefined,
): PipelineStage {
  if (!capture) return stage;
  const binary = !isTextBytes(capture);
  return {
    ...stage,
    outputBytes: capture.length,
    outputCapture: capture,
    outputBinary: binary,
    ...(binary ? {} : { outputLines: countLines(capture) }),
  };
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The chat style's pipeline line (feed-styles.md FST-B-29, round 4 second
 * review): production's command rendering, reused. The line IS RanCard's
 * `PipelineCommandDisplay` (the TUI PRD's unified command display): the
 * command once, each command name in its status colour, `|1.2KB|` counters
 * between doubled pipes (tooltip: bytes, tokens, lines), the stop button
 * for a running command, multi-line commands as written.
 *
 *  - A command name is a button (`data-pipe-stage`, `data-stage-status`): it
 *    opens, under the line, that stage's details (`PipelinePanel`): exit
 *    code / "not executed" / "running", duration, bytes in / out and its
 *    output with line numbers (FST-B-21). One stage open at a time.
 *  - A counter is a button (`data-pipe-bytes`, `data-pipe-binary`): it opens
 *    production's Output Inspection Modal on the bytes of that pipe, text or
 *    a hex viewer with an ASCII column (FST-B-22 in the modal).
 *
 * When the stages are parsed from the command (FST-28) nothing is invented:
 * statuses `unknown` keep the plain text colour, counters appear only when
 * bytes are known, and the panel says what was not reported.
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';

import { OutputInspectionModal } from '@agent-harbor/webui-shared/components/task-details/OutputInspectionModal';
import {
  PipelineCommandDisplay,
  type PipelineStage,
} from '@agent-harbor/webui-shared/components/task-details/cards/RanCard';
import {
  tokenizeCommand,
  type TokenType,
} from '@agent-harbor/webui-shared/utils/commandSyntaxHighlight';
import {
  PIPE_PREVIEW_BYTES,
  countLines,
  formatPipeBytes,
  isTextBytes,
  pipeView,
} from '@agent-harbor/webui-shared/lib/pipe-bytes';

import { CodeLines, digitsOf } from './CodeLines';
import {
  exactBytes,
  formatBytes,
  type FeedItem,
  type FeedPipeline,
  type FeedPipelineStage,
} from './model';
import './pipeline-line.css';

/** The open stage panel of an entry (FST-B-21). */
export interface PipelinePanelKey {
  kind: 'stage';
  index: number;
}

/** One stage open per entry: toggle, close. */
export function createPipelinePanel() {
  const [panel, setPanel] = createSignal<PipelinePanelKey | null>(null);
  const toggle = (index: number) =>
    setPanel(now => (now && now.index === index ? null : { kind: 'stage', index }));
  return { panel, toggle, close: () => setPanel(null) };
}

export type PipelinePanelState = ReturnType<typeof createPipelinePanel>;

// =============================================================================
// Facts
// =============================================================================

const statusAttr = (stage: FeedPipelineStage): ShellStatus =>
  stage.status === 'success'
    ? 'ok'
    : stage.status === 'failure'
      ? 'failed'
      : stage.status === 'skipped'
        ? 'skipped'
        : stage.status === 'running'
          ? 'running'
          : 'unknown';

/** A stage's status in words (the button's name, the panel's chip). */
function stageWords(stage: FeedPipelineStage): string {
  switch (stage.status) {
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

/** The bytes on the pipe after stage `i`: its stdout when the next operator is `|`. */
function pipeBytesAfter(stages: readonly FeedPipelineStage[], i: number): number | null {
  if (stages[i + 1]?.op !== '|') return null;
  const stage = stages[i]!;
  return stage.stdout ? stage.stdout.length : stage.outputBytes;
}

export type NoteTone = 'fail' | 'muted' | 'running' | 'recovered';

/**
 * The overall result in words (FEED-1, FEED-23), overall status first, each
 * part in its own tone: `running` (accent), `exit N` (error), `recovered`
 * (exit 0 although a stage failed: secondary text, an amber glyph), then the
 * failed stages (error, as a group's "1 failed") and the stages not run
 * (muted). [] when all is well.
 */
export function pipelineNote(
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state'>,
): { text: string; tone: NoteTone }[] {
  const pipeline = item.pipeline;
  if (!pipeline) return [];
  const parts: { text: string; tone: NoteTone }[] = [];
  const failed = pipeline.stages.flatMap((stage, i) => (stage.status === 'failure' ? [i] : []));
  const skipped = pipeline.stages.flatMap((stage, i) => (stage.status === 'skipped' ? [i] : []));
  const last = pipeline.stages.length - 1;
  const running = item.state === 'running' || pipeline.stages.some(s => s.status === 'running');
  if (running) parts.push({ text: 'running', tone: 'running' });
  else if (item.exitCode !== undefined && item.exitCode !== 0)
    parts.push({ text: `exit ${item.exitCode}`, tone: 'fail' });
  else if (failed.length > 0)
    // A chain recovered (`… || echo`); a pipeline's exit is its last stage's.
    parts.push({
      text: pipeline.stages.some(stage => stage.op === '||') ? 'recovered' : 'exit 0',
      tone: 'recovered',
    });
  for (const i of failed)
    if (i !== last || item.exitCode === undefined)
      parts.push({ text: `stage ${i + 1} failed`, tone: 'fail' });
  if (skipped.length === 1) parts.push({ text: `stage ${skipped[0]! + 1} not run`, tone: 'muted' });
  else if (skipped.length > 1)
    parts.push({ text: `${skipped.length} stages not run`, tone: 'muted' });
  return parts;
}

/** The overall dot of a pipeline row: `recovered` when it exited 0 after a failed stage. */
export function pipelineRecovered(
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state'>,
): boolean {
  return pipelineNote(item).some(part => part.tone === 'recovered');
}

const formatMs = (ms: number) =>
  ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(ms < 10000 ? 1 : 0)} s`;

// =============================================================================
// The line
// =============================================================================

/** Token type → class (pipeline-line.css): tokens only, both themes. */
const TOKEN_CLASS: Partial<Record<TokenType, string>> = {
  argument: 'pl-t-arg',
  flag: 'pl-t-flag',
  string: 'pl-t-string',
  path: 'pl-t-path',
  operator: 'pl-t-op',
  variable: 'pl-t-var',
  redirection: 'pl-t-redir',
  subshell: 'pl-t-sub',
  comment: 'pl-t-comment',
};

/** A stage's tokens; the command name carries the status colour (from an ancestor's `data-stage-status`). */
function StageTokens(props: { command: string }) {
  return (
    <For each={tokenizeCommand(props.command)}>
      {token =>
        token.type === 'command' ? (
          <span class="pl-name" data-token-type="command">
            {token.value}
          </span>
        ) : (
          <span class={TOKEN_CLASS[token.type] ?? ''}>{token.value}</span>
        )
      }
    </For>
  );
}

/**
 * The shell grammar of the pipeline line for one command (exported, API
 * stable): its tokens with the syntax classes of pipeline-line.css; the
 * command name (`.pl-name`) takes the status colour of the nearest
 * `[data-stage-status]` ancestor. Use `ShellLine` for a self-contained span.
 */
export function highlightShell(command: string): JSX.Element {
  return <StageTokens command={command} />;
}

/** A command's status for `ShellLine` (the `data-stage-status` values). */
export type ShellStatus = 'ok' | 'failed' | 'skipped' | 'running' | 'unknown';

export interface ShellLineProps {
  command: string;
  /** Colours the command name as the pipeline line does; default `unknown` (plain). */
  status?: ShellStatus;
  /** Draw the `$` prompt before it. */
  prompt?: boolean;
  class?: string;
}

/**
 * One command in the pipeline line's grammar (exported, API stable): an
 * inline code-font span, syntax-highlighted, the command name in its
 * status colour (succeeded, failed, not executed, running with a pulse).
 * Truncation / wrapping is the caller's (it is an inline element).
 */
export function ShellLine(props: ShellLineProps): JSX.Element {
  return (
    <span
      class={`pl-shell${props.class ? ` ${props.class}` : ''}`}
      data-stage-status={props.status ?? 'unknown'}
    >
      <Show when={props.prompt}>
        <span class="pl-prompt" aria-hidden="true">
          ${' '}
        </span>
      </Show>
      <StageTokens command={props.command} />
    </span>
  );
}

// =============================================================================
// The line: production's PipelineCommandDisplay
// =============================================================================

/** The feed's stages as RanCard's `PipelineStage`s (operators, statuses, pipe facts). */
export function toDisplayStages(pipeline: FeedPipeline): PipelineStage[] {
  return pipeline.stages.map(stage => {
    const out = stage.stdout;
    const binary = out ? !isTextBytes(out) : false;
    return {
      command: stage.command,
      op: stage.op,
      exitCode: stage.exitCode,
      // Only known bytes make a counter (FST-28: nothing invented).
      outputBytes: out ? out.length : (stage.outputBytes ?? 0),
      skipped: stage.skipped,
      status: stage.status,
      ...(out && !binary ? { outputLines: countLines(out) } : {}),
      ...(out ? { outputBinary: binary } : {}),
    };
  });
}

/** The pipe whose bytes the Output Inspection Modal shows: the stage that wrote them. */
interface PipeOpen {
  index: number;
}

export interface PipelineLineProps {
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state' | 'command'>;
  panel: PipelinePanelState;
}

/**
 * The pipeline in a chat row's header: RanCard's line, inline (the row draws
 * the `$`), command names opening the stage panel, counters opening the
 * Output Inspection Modal on the pipe's bytes.
 */
export function PipelineLine(props: PipelineLineProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  const stages = createMemo(() =>
    props.item.pipeline ? toDisplayStages(props.item.pipeline) : [],
  );
  const [pipe, setPipe] = createSignal<PipeOpen | null>(null);
  const running = () =>
    props.item.state === 'running' || stages().some(stage => stage.status === 'running');
  /**
   * In a flex header the line spans the row; the cells after it overlay its
   * right edge, and `--pl-reserve` (what they show plus the gap) keeps the
   * first line clear of them (pipeline-line.css).
   */
  onMount(() => {
    const el = root;
    const head = el?.parentElement;
    if (!el || !head || getComputedStyle(head).display !== 'flex') return;
    const measure = () => {
      const gap = parseFloat(getComputedStyle(head).columnGap) || 0;
      const right = head.getBoundingClientRect().right;
      let left = right;
      let overlap = 0;
      for (let next = el.nextElementSibling; next; next = next.nextElementSibling) {
        if (getComputedStyle(next).display === 'none') continue;
        const boxes = next.classList.contains('cr-detail')
          ? [...next.children].map(child => child.getBoundingClientRect())
          : [next.getBoundingClientRect()];
        for (const box of boxes) if (box.width > 0) left = Math.min(left, box.left);
        overlap += next.getBoundingClientRect().width + gap;
      }
      el.style.setProperty('--pl-reserve', `${Math.ceil(left < right ? right - left + gap : 0)}px`);
      el.style.setProperty('--pl-overlap', `${Math.ceil(overlap)}px`);
    };
    const observer = new ResizeObserver(measure);
    const watch = () => {
      observer.disconnect();
      for (let next = el.nextElementSibling; next; next = next.nextElementSibling) {
        observer.observe(next);
      }
      measure();
    };
    // The disclosure and the hover actions come and go: re-watch the header's cells.
    const cells = new MutationObserver(watch);
    cells.observe(head, { childList: true, subtree: true, characterData: true });
    watch();
    onCleanup(() => {
      observer.disconnect();
      cells.disconnect();
    });
  });
  /**
   * FEED-1's one cue after the line, as production would read: nothing on
   * success (nor for a recovered chain: its dot and red command name say
   * it), `exit N` on failure, `running` while running.
   */
  const cue = (): { text: string; tone: 'fail' | 'running' } | null => {
    if (running()) return { text: 'running', tone: 'running' };
    const exit = props.item.exitCode;
    return exit !== undefined && exit !== 0 ? { text: `exit ${exit}`, tone: 'fail' } : null;
  };
  const open = () => {
    const p = pipe();
    const pipeline = props.item.pipeline;
    if (!p || !pipeline) return null;
    const stage = pipeline.stages[p.index];
    const next = pipeline.stages[p.index + 1];
    return stage ? { stage, next, display: stages()[p.index]! } : null;
  };
  return (
    <div class="pl" ref={root} data-pipeline-line="">
      <PipelineCommandDisplay
        command={
          props.item.command ??
          stages()
            .map(s => s.command)
            .join(' | ')
        }
        pipelineStages={stages()}
        {...(props.item.exitCode !== undefined ? { exitCode: props.item.exitCode } : {})}
        isRunning={running()}
        // The prototype has no process to stop; the button is production's.
        onStop={() => {}}
        variant="inline"
        prompt={false}
        expandedStage={props.panel.panel()?.index ?? null}
        onCommandClick={i => props.panel.toggle(i)}
        onBytesClick={i => setPipe({ index: i })}
        trailing={
          <Show when={cue()}>
            {c => (
              <span class="pl-cue" data-tone={c().tone}>
                {c().text}
              </span>
            )}
          </Show>
        }
      />
      <Portal>
        <Show when={open()}>
          {o => (
            <OutputInspectionModal
              isOpen
              onClose={() => setPipe(null)}
              command={`${o().stage.command} | ${o().next?.command ?? ''}`.trim()}
              title={`after \`${o().stage.command}\` · ${formatBytes(o().display.outputBytes)}`}
              lines={
                o().stage.stdout
                  ? []
                  : [
                      {
                        content: `${exactBytes(o().display.outputBytes)} flowed through this pipe; its contents were not captured.`,
                        isStderr: false,
                      },
                    ]
              }
              {...(o().stage.stdout ? { bytes: o().stage.stdout! } : {})}
              totalBytes={o().display.outputBytes}
              exitCode={o().stage.exitCode}
            />
          )}
        </Show>
      </Portal>
    </div>
  );
}

// =============================================================================
// The stage panel
// =============================================================================

/** A stage's output: text with line numbers (the first 4 KiB, then "… N more bytes"), or binary. */
function StageOutput(props: { bytes: Uint8Array; stderr?: string | undefined }) {
  const [all, setAll] = createSignal(false);
  const view = createMemo(() => pipeView(props.bytes, all() ? Infinity : PIPE_PREVIEW_BYTES));
  const errs = () => (props.stderr ? props.stderr.replace(/\n$/, '').split('\n') : []);
  const text = () => {
    const v = view();
    return v.kind === 'text' ? v : null;
  };
  const lines = () => [...errs(), ...(props.bytes.length ? (text()?.lines ?? []) : [])];
  return (
    <>
      <Show
        when={lines().length}
        fallback={
          <Show when={text()}>
            <div class="pl-empty">No output.</div>
          </Show>
        }
      >
        <CodeLines
          lines={lines()}
          gutterDigits={digitsOf(errs().length + (text()?.totalLines ?? 0))}
          stderr={new Set(errs().map((_, k) => k))}
          tone="open"
          wrap
          class="pl-code"
        />
      </Show>
      <Show when={!text()}>
        <div class="pl-empty">
          Binary output ({exactBytes(props.bytes.length)}): open it from the byte counter after this
          command.
        </div>
      </Show>
      <Show when={text() && (view().moreBytes > 0 || all())}>
        <div class="pl-more">
          <Show when={!all()}>
            <span>… {view().moreBytes.toLocaleString('en-US')} more bytes</span>
          </Show>
          <button type="button" class="pl-link" onClick={() => setAll(v => !v)}>
            {all() ? 'Show the first 4 KiB' : 'Open full output'}
          </button>
        </div>
      </Show>
    </>
  );
}

function Fact(props: { label: string; children: JSX.Element; title?: string | undefined }) {
  return (
    <span class="pl-fact" title={props.title}>
      <span class="pl-fact-label">{props.label}</span>
      <span class="pl-fact-value">{props.children}</span>
    </span>
  );
}

function StageBody(props: { pipeline: FeedPipeline; index: number }) {
  const stage = () => props.pipeline.stages[props.index]!;
  const bytesIn = () =>
    stage().op === '|' ? pipeBytesAfter(props.pipeline.stages, props.index - 1) : null;
  const bytesOut = () => (stage().stdout ? stage().stdout!.length : stage().outputBytes);
  const reason = () => {
    const stages = props.pipeline.stages;
    let k = props.index - 1;
    while (k >= 0 && stages[k]!.status === 'skipped') k--;
    const prev = stages[k];
    if (!prev) return 'It was not executed.';
    const op = stage().op;
    return `Not executed: stage ${k + 1} ${prev.status === 'failure' ? `failed (exit ${prev.exitCode ?? '?'})` : 'succeeded'} and \`${op}\` skips the rest.`;
  };
  return (
    <>
      <div class="pl-facts">
        <span class="pl-chip" data-stage-status={statusAttr(stage())}>
          <Show when={stage().status === 'running'}>
            <span class="pl-note-dot" aria-hidden="true" />
          </Show>
          {stageWords(stage())}
        </span>
        <Show when={stage().durationMs !== undefined}>
          <Fact label="took">{formatMs(stage().durationMs!)}</Fact>
        </Show>
        <Show when={bytesIn() !== null}>
          <Fact label="in" title={exactBytes(bytesIn()!)}>
            {formatPipeBytes(bytesIn()!)}
          </Fact>
        </Show>
        <Show when={bytesOut() !== null && stage().status !== 'skipped'}>
          <Fact label="out" title={exactBytes(bytesOut()!)}>
            {formatPipeBytes(bytesOut()!)}
          </Fact>
        </Show>
        <Show when={stage().stderrBytes}>
          <Fact label="stderr" title={exactBytes(stage().stderrBytes!)}>
            {formatPipeBytes(stage().stderrBytes!)}
          </Fact>
        </Show>
      </div>
      <Show when={stage().status !== 'skipped'} fallback={<div class="pl-empty">{reason()}</div>}>
        <Show
          when={stage().stdout || stage().stderr}
          fallback={
            <div class="pl-empty">
              {stage().status === 'running'
                ? 'No output yet.'
                : props.pipeline.source === 'parsed'
                  ? 'Stage results not reported by the agent; the overall exit is shown on the last stage.'
                  : 'Output not captured: the agent reported no stage streams.'}
            </div>
          }
        >
          <StageOutput bytes={stage().stdout ?? new Uint8Array()} stderr={stage().stderr} />
        </Show>
      </Show>
    </>
  );
}

export interface PipelinePanelProps {
  item: Pick<FeedItem, 'pipeline'>;
  panel: PipelinePanelState;
}

/** The open stage's details, under the line (FST-B-21). */
export function PipelinePanel(props: PipelinePanelProps): JSX.Element {
  return (
    <Show when={props.item.pipeline && props.panel.panel()} keyed>
      {key => {
        const pipeline = () => props.item.pipeline!;
        const stage = () => pipeline().stages[key.index];
        return (
          <Show when={stage()}>
            <div
              class="pl-panel"
              data-pipe-panel="stage"
              data-index={key.index}
              role="region"
              aria-label={`Stage ${key.index + 1} details`}
              onClick={event => event.stopPropagation()}
            >
              <div class="pl-panel-head">
                <span class="pl-panel-title">
                  <span class="pl-panel-kind">Stage {key.index + 1}</span>
                  <span class="pl-panel-cmd" data-stage-status={statusAttr(stage()!)}>
                    <StageTokens command={stage()!.command} />
                  </span>
                </span>
                <button
                  type="button"
                  class="pl-close"
                  aria-label="Close"
                  title="Close"
                  onClick={() => props.panel.close()}
                >
                  <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true">
                    <path
                      d="M3 3l6 6M9 3l-6 6"
                      stroke="currentColor"
                      stroke-width="1.5"
                      stroke-linecap="round"
                    />
                  </svg>
                </button>
              </div>
              <StageBody pipeline={pipeline()} index={key.index} />
            </div>
          </Show>
        );
      }}
    </Show>
  );
}

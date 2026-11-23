/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The chat style's pipeline line (feed-styles.md FST-B-20..22, round 4):
 * production's `PipelineCommandDisplay` (RanCard.tsx) and the TUI PRD's
 * unified command display, polished.
 *
 *  - At rest, one shell-like line in the code font: syntax-highlighted
 *    arguments, flags, strings, paths, variables, operators and
 *    redirections; each stage's command name coloured by its status
 *    (succeeded, failed, not executed, running with a pulse); after each
 *    `|` the bytes that flowed through it as `|1.2K|`; the overall result
 *    in words at the end (`exit 1`, `stage 2 failed`, `running`, FEED-1).
 *    The line wraps between stages (each stage keeps together while it
 *    fits) and never leaves the column.
 *  - Each stage is a button (`data-pipe-stage`, `data-stage-status`): it
 *    opens, under the line, that stage's output (stderr marked), exit
 *    code / "not executed" / "running", duration and bytes in / out.
 *  - Each counter is a button (`data-pipe-bytes`, `data-pipe-binary`): it
 *    opens the bytes on that pipe, text with line numbers or a hex dump
 *    (pipe-bytes.ts), the first 4 KiB and "… N more bytes".
 *  - One panel per entry at a time; a second click closes it. Panels open
 *    below the line only, so nothing on the line moves (FST-B-24).
 *
 * When the stages are parsed from the command (FST-28) nothing is invented:
 * statuses `unknown` keep the plain text colour, counters appear only when
 * bytes are known, and the panel says what was not reported.
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  tokenizeCommand,
  type TokenType,
} from '@agent-harbor/webui-shared/utils/commandSyntaxHighlight';

import { CodeLines, digitsOf } from './CodeLines';
import { exactBytes, type FeedItem, type FeedPipeline, type FeedPipelineStage } from './model';
import {
  PIPE_PREVIEW_BYTES,
  asciiOf,
  countLines,
  estimateTokens,
  formatPipeBytes,
  hex2,
  hexLineChars,
  pipeView,
  type HexLine,
  type HexWidth,
} from './pipe-bytes';
import './pipeline-line.css';

/** The open panel of an entry: a stage's details or a pipe's bytes. */
export interface PipelinePanelKey {
  kind: 'stage' | 'pipe';
  /** The stage index; for a pipe, the stage it comes out of. */
  index: number;
  /** The viewport x of the clicked control's centre (the panel's notch points at it). */
  x: number;
}

/** One panel open per entry (FST-B-21): toggle, close. */
export function createPipelinePanel() {
  const [panel, setPanel] = createSignal<PipelinePanelKey | null>(null);
  const toggle = (next: PipelinePanelKey) => {
    const now = panel();
    setPanel(now && now.kind === next.kind && now.index === next.index ? null : next);
  };
  return { panel, toggle, close: () => setPanel(null) };
}

export type PipelinePanelState = ReturnType<typeof createPipelinePanel>;

// =============================================================================
// Facts
// =============================================================================

type StageStatusAttr = ShellStatus;

const statusAttr = (stage: FeedPipelineStage): StageStatusAttr =>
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
 * (muted). [] when all is well. The chat row shows it in its right-hand
 * meta slot (`pipelineMeta`).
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

/** `pipelineNote` as the chat row's meta parts (`{ text, cls }`; pipeline-line.css tones). */
export function pipelineMeta(
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state'>,
): { text: string; cls: string }[] {
  return pipelineNote(item).map(part => ({ text: part.text, cls: `pl-meta pl-meta-${part.tone}` }));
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

/**
 * Stages and counters are inline buttons (`role=button`): a real <button> is
 * an atomic inline-block in Chrome, so a long stage could not wrap with the
 * line. Enter / Space activate them like a button.
 */
const INLINE_BUTTON = {
  role: 'button',
  tabindex: 0,
  onKeyDown: (event: KeyboardEvent) => {
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    (event.currentTarget as HTMLElement).click();
  },
} as const;

/** The centre of the control's first line box (a wrapped stage has several). */
function xOf(event: MouseEvent): number {
  const target = event.currentTarget as HTMLElement;
  const box = target.getClientRects()[0] ?? target.getBoundingClientRect();
  return box.left + Math.min(box.width, 160) / 2;
}

export interface PipelineLineProps {
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state' | 'command'>;
  panel: PipelinePanelState;
  /** Draw the `$` prompt (the row may draw its own). */
  prompt?: boolean;
  /** Say the result in words at the end of the line (default: the row's meta slot says it). */
  inlineNote?: boolean;
}

export function PipelineLine(props: PipelineLineProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  const stages = () => props.item.pipeline?.stages ?? [];
  const note = createMemo(() => pipelineNote(props.item));
  const isOpen = (kind: 'stage' | 'pipe', i: number) => {
    const p = props.panel.panel();
    return p !== null && p.kind === kind && p.index === i;
  };
  /**
   * In a flex header the line spans the row; the cells after it overlay its
   * right edge, and `--pl-reserve` (their widths plus the gaps) keeps the
   * first line clear of them (pipeline-line.css).
   */
  onMount(() => {
    const el = root;
    const head = el?.parentElement;
    if (!el || !head || getComputedStyle(head).display !== 'flex') return;
    /**
     * Reserve only what the cells after the line SHOW: the right-aligned
     * detail's own text, not its fixed-width box (pipeline-line.css moves the
     * disclosure next to the time), so the line keeps to one row whenever it
     * fits the column minus that meta.
     */
    const measure = () => {
      const gap = parseFloat(getComputedStyle(head).columnGap) || 0;
      const right = head.getBoundingClientRect().right;
      let left = right;
      for (let next = el.nextElementSibling; next; next = next.nextElementSibling) {
        if (getComputedStyle(next).display === 'none') continue;
        const boxes = next.classList.contains('cr-detail')
          ? [...next.children].map(child => child.getBoundingClientRect())
          : [next.getBoundingClientRect()];
        for (const box of boxes) if (box.width > 0) left = Math.min(left, box.left);
      }
      const reserve = left < right ? right - left + gap : 0;
      el.style.setProperty('--pl-reserve', `${Math.ceil(reserve)}px`);
      // The cells' full boxes: how far the line's box runs under them.
      let overlap = 0;
      for (let next = el.nextElementSibling; next; next = next.nextElementSibling) {
        if (getComputedStyle(next).display === 'none') continue;
        overlap += next.getBoundingClientRect().width + gap;
      }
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
  return (
    <div class="pl" ref={root} data-pipeline-line="">
      <Show when={props.prompt}>
        <span class="pl-prompt" aria-hidden="true">
          ${' '}
        </span>
      </Show>
      <For each={stages()}>
        {(stage, i) => {
          const pipe = () => (i() > 0 ? pipeBytesAfter(stages(), i() - 1) : null);
          const binary = () => {
            const prev = stages()[i() - 1];
            return prev?.stdout ? pipeView(prev.stdout, 512).kind === 'binary' : false;
          };
          const pipeTitle = () => {
            const prev = stages()[i() - 1]!;
            const n = pipe()!;
            const lines = prev.stdout && !binary() ? countLines(prev.stdout) : null;
            return [
              exactBytes(n),
              binary() ? 'binary' : lines !== null ? `${lines} line${lines === 1 ? '' : 's'}` : '',
              `~${estimateTokens(n).toLocaleString('en-US')} tokens`,
              `stage ${i()} → stage ${i() + 1}`,
            ]
              .filter(Boolean)
              .join(' · ');
          };
          return (
            <>
              {i() > 0 ? ' ' : ''}
              <span class="pl-seg" data-first={i() === 0 ? '' : undefined} title={stage.command}>
                <Show when={stage.op}>
                  <Show
                    when={stage.op === '|' && pipe()}
                    fallback={<span class="pl-op">{stage.op}</span>}
                  >
                    <span
                      {...INLINE_BUTTON}
                      class="pl-bytes"
                      data-pipe-bytes={i() - 1}
                      data-pipe-binary={binary() ? '' : undefined}
                      aria-expanded={isOpen('pipe', i() - 1)}
                      aria-label={`Pipe ${i()}: ${pipeTitle()}. Show the bytes`}
                      title={pipeTitle()}
                      onClick={event => {
                        event.stopPropagation();
                        props.panel.toggle({
                          kind: 'pipe',
                          index: i() - 1,
                          x: xOf(event),
                        });
                      }}
                    >
                      <span class="pl-bytes-bar" aria-hidden="true">
                        |
                      </span>
                      <span class="pl-bytes-n">{formatPipeBytes(pipe()!)}</span>
                      <span class="pl-bytes-bar" aria-hidden="true">
                        |
                      </span>
                    </span>
                  </Show>{' '}
                </Show>
                <span
                  {...INLINE_BUTTON}
                  class="pl-stage"
                  data-pipe-stage={i()}
                  data-stage-status={statusAttr(stage)}
                  aria-expanded={isOpen('stage', i())}
                  aria-label={`Stage ${i() + 1}, ${stage.command}: ${stageWords(stage)}. Show details`}
                  title={`Stage ${i() + 1}: ${stageWords(stage)}`}
                  onClick={event => {
                    event.stopPropagation();
                    props.panel.toggle({ kind: 'stage', index: i(), x: xOf(event) });
                  }}
                >
                  <StageTokens command={stage.command} />
                </span>
              </span>
            </>
          );
        }}
      </For>
      <Show when={props.inlineNote && note().length}>
        {' '}
        <span class="pl-note">
          <For each={note()}>
            {(part, k) => (
              <>
                <Show when={k() > 0}>
                  <span class="pl-note-sep" aria-hidden="true">
                    ·
                  </span>
                </Show>
                <span class="pl-note-part" data-tone={part.tone}>
                  <Show when={part.tone === 'running'}>
                    <span class="pl-note-dot" aria-hidden="true" />
                  </Show>
                  {part.text}
                </span>
              </>
            )}
          </For>
        </span>
      </Show>
    </div>
  );
}

// =============================================================================
// Panels
// =============================================================================

function HexRow(props: { line: HexLine; perLine: HexWidth }) {
  const cls = (b: number) =>
    b === 0 ? 'pl-hx-0' : b >= 0x20 && b < 0x7f ? 'pl-hx-p' : b < 0x80 ? 'pl-hx-c' : 'pl-hx-h';
  const cells = () => {
    const out: JSX.Element[] = [];
    for (let k = 0; k < props.perLine; k++) {
      const b = props.line.bytes[k];
      if (k === props.perLine / 2) out.push(' ');
      out.push(k === 0 ? '' : ' ');
      out.push(b === undefined ? '  ' : <span class={cls(b)}>{hex2(b)}</span>);
    }
    return out;
  };
  if (props.line.repeat) {
    return (
      <div
        class="pl-hex-line pl-hex-repeat"
        title={`From ${props.line.offset}: the line above, repeated`}
      >
        *
      </div>
    );
  }
  if (props.line.bytes.length === 0) {
    return (
      <div class="pl-hex-line" title="End: the total length">
        <span class="pl-hex-off">{props.line.offset}</span>
      </div>
    );
  }
  return (
    <div class="pl-hex-line">
      <span class="pl-hex-off">{props.line.offset}</span>
      <span class="pl-hex-bytes">{cells()}</span>
      <span class="pl-hex-ascii">
        <span class="pl-hex-edge">|</span>
        {props.line.bytes.map(b => (
          <span class={cls(b)}>{asciiOf(b)}</span>
        ))}
        <span class="pl-hex-edge">|</span>
      </span>
    </div>
  );
}

/** Bytes as text (line numbers) or a hex dump, the first 4 KiB, then "… N more bytes". */
function Bytes(props: { bytes: Uint8Array; stderr?: string | undefined }) {
  const [all, setAll] = createSignal(false);
  /** 16 bytes a line when the panel fits `hexdump -C`'s 78 columns, else 8 (FST-B-22). */
  const [perLine, setPerLine] = createSignal<HexWidth>(16);
  let box: HTMLDivElement | undefined;
  onMount(() => {
    if (!box) return;
    const fit = () => {
      const probe = document.createElement('span');
      probe.textContent = '0'.repeat(10);
      probe.className = 'pl-hex-probe';
      box!.appendChild(probe);
      const ch = probe.getBoundingClientRect().width / 10 || 7.5;
      probe.remove();
      const room = box!.clientWidth - 24; // the scroller's inline padding
      // 8 bytes a line sets 11 px (FEED-66's floor) with 8 px padding: 11 / 12.5 of the probe's ch.
      setPerLine(room >= hexLineChars(16) * ch ? 16 : 8);
    };
    const observer = new ResizeObserver(fit);
    observer.observe(box);
    fit();
    onCleanup(() => observer.disconnect());
  });
  const view = createMemo(() =>
    pipeView(props.bytes, all() ? Infinity : PIPE_PREVIEW_BYTES, perLine()),
  );
  const errs = () => (props.stderr ? props.stderr.replace(/\n$/, '').split('\n') : []);
  const text = () => {
    const v = view();
    return v.kind === 'text' ? v : null;
  };
  const hex = () => {
    const v = view();
    return v.kind === 'binary' ? v.lines : [];
  };
  const lines = () => [...errs(), ...(props.bytes.length ? (text()?.lines ?? []) : [])];
  return (
    <div class="pl-bytes-box" ref={box}>
      <Show when={text() || errs().length}>
        <Show when={lines().length} fallback={<div class="pl-empty">No output.</div>}>
          <CodeLines
            lines={lines()}
            gutterDigits={digitsOf(errs().length + (text()?.totalLines ?? 0))}
            stderr={new Set(errs().map((_, k) => k))}
            tone="open"
            wrap
            class="pl-code"
          />
        </Show>
      </Show>
      <Show when={hex().length}>
        <div
          class="pl-hex"
          data-hex-dump=""
          data-per-line={perLine()}
          role="group"
          aria-label="Hex dump"
        >
          <div class="pl-hex-scroll" tabindex={0}>
            <For each={hex()}>{line => <HexRow line={line} perLine={perLine()} />}</For>
          </div>
        </div>
      </Show>
      <Show when={view().moreBytes > 0 || all()}>
        <div class="pl-more">
          <Show when={!all()}>
            <span>… {view().moreBytes.toLocaleString('en-US')} more bytes</span>
          </Show>
          <button type="button" class="pl-link" onClick={() => setAll(v => !v)}>
            {all() ? 'Show the first 4 KiB' : 'Open full output'}
          </button>
        </div>
      </Show>
    </div>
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
          <Bytes bytes={stage().stdout ?? new Uint8Array()} stderr={stage().stderr} />
        </Show>
      </Show>
    </>
  );
}

function PipeBody(props: { pipeline: FeedPipeline; index: number }) {
  const stage = () => props.pipeline.stages[props.index]!;
  const n = () => pipeBytesAfter(props.pipeline.stages, props.index) ?? 0;
  const binary = () => (stage().stdout ? pipeView(stage().stdout!, 512).kind === 'binary' : false);
  const lines = () => (stage().stdout && !binary() ? countLines(stage().stdout!) : null);
  return (
    <>
      <div class="pl-facts">
        <span class="pl-chip" data-kind={binary() ? 'binary' : 'text'}>
          {binary() ? 'binary · hex dump' : 'text'}
        </span>
        <Fact label="bytes" title={exactBytes(n())}>
          {n().toLocaleString('en-US')}
        </Fact>
        <Show when={lines() !== null}>
          <Fact label="lines">{lines()!.toLocaleString('en-US')}</Fact>
        </Show>
        <Fact label="tokens">~{estimateTokens(n()).toLocaleString('en-US')}</Fact>
      </div>
      <Show
        when={stage().stdout}
        fallback={
          <div class="pl-empty">
            {formatPipeBytes(n())} flowed through this pipe; its contents were not captured.
          </div>
        }
      >
        {bytes => <Bytes bytes={bytes()} />}
      </Show>
    </>
  );
}

export interface PipelinePanelProps {
  item: Pick<FeedItem, 'pipeline'>;
  panel: PipelinePanelState;
}

/** The open stage's details or pipe's bytes, under the line (FST-B-21/22). */
export function PipelinePanel(props: PipelinePanelProps): JSX.Element {
  return (
    <Show when={props.item.pipeline && props.panel.panel()} keyed>
      {key => {
        const pipeline = () => props.item.pipeline!;
        const stage = () => pipeline().stages[key.index];
        const next = () => pipeline().stages[key.index + 1];
        return (
          <Show when={stage()}>
            <div
              class="pl-panel"
              data-pipe-panel={key.kind}
              data-index={key.index}
              role="region"
              aria-label={
                key.kind === 'stage'
                  ? `Stage ${key.index + 1} details`
                  : `Bytes through pipe ${key.index + 1}`
              }
              onClick={event => event.stopPropagation()}
            >
              <div class="pl-panel-head">
                <span class="pl-panel-title">
                  <Show
                    when={key.kind === 'stage'}
                    fallback={
                      <>
                        <span class="pl-panel-kind">Pipe</span>
                        <span class="pl-panel-cmd">
                          <StageTokens command={stage()!.command} />
                        </span>
                        <span class="pl-panel-arrow" aria-label="into">
                          →
                        </span>
                        <span class="pl-panel-cmd">
                          <StageTokens command={next()?.command ?? ''} />
                        </span>
                      </>
                    }
                  >
                    <span class="pl-panel-kind">Stage {key.index + 1}</span>
                    <span class="pl-panel-cmd" data-stage-status={statusAttr(stage()!)}>
                      <StageTokens command={stage()!.command} />
                    </span>
                  </Show>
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
              <Show
                when={key.kind === 'stage'}
                fallback={<PipeBody pipeline={pipeline()} index={key.index} />}
              >
                <StageBody pipeline={pipeline()} index={key.index} />
              </Show>
            </div>
          </Show>
        );
      }}
    </Show>
  );
}

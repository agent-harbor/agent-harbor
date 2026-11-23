/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A pipeline in a chat row (feed-styles.md FST-B-21/29/32/33). The line is
 * NOT drawn here: it is production's one command line (`CommandLine`,
 * webui-shared RanCard), with the `| ~1.2 KB` inlay counters (a click opens
 * production's Output Inspection Modal on the pipe's captured bytes) and
 * command names as buttons. This file adds what only the prototype has:
 *
 *  - `toDisplayStages`: the feed's stages as `CommandLine` stages (captures,
 *    lines, binary; FST-28: nothing invented — counters only for known bytes);
 *  - `reserveHeaderSpace`: in the chat header the line spans the row and the
 *    cells after it overlay its right edge; it keeps the first line clear;
 *  - `PipelinePanel`: a command name's stage details under the line (exit
 *    code / "not executed" / "running", duration, bytes in / out and the
 *    output with line numbers, FST-B-21), one stage open at a time;
 *  - `pipelineRecovered`: a chain that exited 0 after a failed stage.
 */

import { Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

import {
  CommandLine,
  stageFromCapture,
  type PipelineStage,
} from '@agent-harbor/webui-shared/components/task-details/cards/RanCard';
import {
  PIPE_PREVIEW_BYTES,
  exactBytes,
  formatBytes,
  pipeView,
} from '@agent-harbor/webui-shared/lib/pipe-bytes';

import { CodeLines, digitsOf } from './CodeLines';
import type { FeedItem, FeedPipeline, FeedPipelineStage } from './model';
import './stage-panel.css';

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

/** The feed's stages as `CommandLine` stages (operators, statuses, pipe captures). */
export function toDisplayStages(pipeline: FeedPipeline): PipelineStage[] {
  return pipeline.stages.map(stage =>
    stageFromCapture(
      {
        command: stage.command,
        op: stage.op,
        exitCode: stage.exitCode,
        // Only known bytes make a counter (FST-28: nothing invented).
        outputBytes: stage.outputBytes ?? 0,
        skipped: stage.skipped,
        status: stage.status,
      },
      stage.stdout,
    ),
  );
}

/** A chain that exited 0 although a stage failed (`… || echo`): its dot is amber. */
export function pipelineRecovered(
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'state'>,
): boolean {
  const stages = item.pipeline?.stages ?? [];
  const running = item.state === 'running' || stages.some(s => s.status === 'running');
  if (running || (item.exitCode !== undefined && item.exitCode !== 0)) return false;
  return stages.some(s => s.status === 'failure');
}

/**
 * In a flex header the line spans the row; the cells after it overlay its
 * right edge, and `--pl-reserve` (what they show plus the gap) keeps the
 * first line clear of them (stage-panel.css). A `ref` callback (it runs in
 * the component's owner: `onMount` / `onCleanup` attach to the row).
 */
export function reserveHeaderSpace(el: HTMLElement): void {
  onMount(() => {
    const head = el.parentElement;
    if (!head || getComputedStyle(head).display !== 'flex') return;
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
}

// =============================================================================
// The stage panel
// =============================================================================

const statusAttr = (stage: FeedPipelineStage) =>
  ({
    success: 'ok',
    failure: 'failed',
    skipped: 'skipped',
    running: 'running',
    unknown: 'unknown',
  })[stage.status];

/** A stage's status in words (the panel's chip). */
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

const formatMs = (ms: number) =>
  ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(ms < 10000 ? 1 : 0)} s`;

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
            {formatBytes(bytesIn()!)}
          </Fact>
        </Show>
        <Show when={bytesOut() !== null && stage().status !== 'skipped'}>
          <Fact label="out" title={exactBytes(bytesOut()!)}>
            {formatBytes(bytesOut()!)}
          </Fact>
        </Show>
        <Show when={stage().stderrBytes}>
          <Fact label="stderr" title={exactBytes(stage().stderrBytes!)}>
            {formatBytes(stage().stderrBytes!)}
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

/** The open stage's details, under the line (FST-B-21); its command is the shared line too. */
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
                  <CommandLine
                    command={stage()!.command}
                    status={stage()!.status}
                    variant="inline"
                    prompt={false}
                    class="pl-panel-cmd"
                  />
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

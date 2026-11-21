/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A shell pipeline or command chain (FST-27/28) with the information of
 * production's `PipelineCommandDisplay` (RanCard.tsx): every stage's command
 * syntax-highlighted (`tokenizeCommand` / `renderTokens`), its status in
 * colour AND text (`stageStatusLabel`), the operator between stages, the
 * bytes on each pipe (`formatBytes` as production, the exact count in the
 * tooltip), skipped stages muted and labelled, the overall exit, and the
 * output with its stderr gutter (`!`) and `… +N lines`. When the agent did
 * not report the stages (`source: 'parsed'`) one quiet line says so.
 *
 * Layouts: `inline` (one wrapped command line, production's grammar) and
 * `stages` (one flat table, hairline row separators, no boxes: index, the
 * pipe INTO the stage — its operator and, for `|`, the bytes the previous
 * stage wrote into it, as production puts them on the pipe —, the command,
 * the status as dot + text, and the bytes a stage wrote to the terminal
 * (the last stage, and a stage followed by `&&` / `||` / `;`)). Every byte
 * count once, in `formatBytes`, the exact count in its tooltip. The
 * expanded entry uses `stages`. `--fd-block-surface` / `--fd-block-border`
 * re-add a surface (feed-detail.css).
 */

import { For, Show, createSignal, type JSX } from 'solid-js';

import {
  renderTokens,
  tokenizeCommand,
} from '@agent-harbor/webui-shared/utils/commandSyntaxHighlight';

import './feed-detail.css';
import {
  exactBytes,
  formatBytes,
  isStderrLine,
  stageStatusLabel,
  type FeedItem,
  type FeedPipeline,
  type FeedPipelineStage,
} from './model';

/** Production's `formatBytes` (now in model.ts; re-exported for the round-2 renderers). */
export { exactBytes, formatBytes };

/** A stage's command, highlighted, its command name coloured by the stage's status. */
function StageCommand(props: { stage: FeedPipelineStage }) {
  return (
    <>
      {tokenizeCommand(props.stage.command).map(token =>
        token.type === 'command' ? (
          <span class={`fd-cmd-${props.stage.status}`} data-token-type="command">
            {token.value}
          </span>
        ) : (
          renderTokens([token])
        ),
      )}
    </>
  );
}

function Status(props: { stage: FeedPipelineStage }) {
  return (
    <span class="fd-status" data-status={props.stage.status}>
      {stageStatusLabel(props.stage)}
    </span>
  );
}

/** Production shows a pipe's bytes only when non-zero. */
function PipeBytes(props: { bytes: number | null }) {
  return (
    <Show when={props.bytes}>
      <span class="fd-op-bytes" title={`${exactBytes(props.bytes!)} through the pipe`}>
        {formatBytes(props.bytes!)}
      </span>
    </Show>
  );
}

function InlineLine(props: { pipeline: FeedPipeline }) {
  return (
    <div class="fd-pipeline-inline">
      <span class="select-none" style={{ color: 'var(--fd-muted-fg)' }} aria-hidden="true">
        ${' '}
      </span>
      <For each={props.pipeline.stages}>
        {(stage, i) => (
          <>
            <Show when={stage.op}>
              {' '}
              <span class="fd-op">{stage.op}</span>
              <Show when={stage.op === '|'}>
                {' '}
                <PipeBytes bytes={props.pipeline.stages[i() - 1]?.outputBytes ?? null} />
              </Show>{' '}
            </Show>
            <span
              data-testid="fd-pipeline-stage"
              data-status={stage.status}
              title={stageStatusLabel(stage)}
              class={stage.skipped ? 'opacity-60' : ''}
            >
              <StageCommand stage={stage} />
            </span>
          </>
        )}
      </For>
    </div>
  );
}

/** The bytes a stage wrote to the terminal: not into a pipe (the last stage, or one before `&&` / `||` / `;`). */
function terminalBytes(stages: readonly FeedPipelineStage[], i: number): number | null {
  const stage = stages[i]!;
  if (stage.skipped || stages[i + 1]?.op === '|') return null;
  return stage.outputBytes;
}

function StageRows(props: { pipeline: FeedPipeline }) {
  const stages = () => props.pipeline.stages;
  return (
    <table class="fd-stage-table" aria-label="Pipeline stages">
      <thead class="sr-only">
        <tr>
          <th scope="col">Stage</th>
          <th scope="col">Input</th>
          <th scope="col">Command</th>
          <th scope="col">Status</th>
          <th scope="col">Output</th>
        </tr>
      </thead>
      <tbody>
        <For each={stages()}>
          {(stage, i) => {
            const piped = () =>
              stage.op === '|' ? (stages()[i() - 1]?.outputBytes ?? null) : null;
            const out = () => terminalBytes(stages(), i());
            return (
              <tr class="fd-stage" data-testid="fd-pipeline-stage" data-status={stage.status}>
                <td class="fd-stage-index">{i() + 1}</td>
                <td class="fd-stage-pipe">
                  <Show when={stage.op}>
                    <span class="fd-op" title={`operator ${stage.op}`}>
                      {stage.op}
                    </span>
                    <Show when={piped()}>
                      {' '}
                      <span
                        class="fd-op-bytes"
                        data-testid="fd-pipe-bytes"
                        title={`${exactBytes(piped()!)} from stage ${i()} into stage ${i() + 1}`}
                      >
                        {formatBytes(piped()!)}
                      </span>
                    </Show>
                  </Show>
                </td>
                <td class="fd-stage-command">
                  <StageCommand stage={stage} />
                </td>
                <td class="fd-stage-status">
                  <Status stage={stage} />
                </td>
                <td
                  class="fd-stage-bytes"
                  title={
                    stage.skipped
                      ? 'skipped: no output'
                      : out() !== null
                        ? `${exactBytes(out()!)} to the output`
                        : stages()[i() + 1]?.op === '|'
                          ? 'output goes into the next stage (on its pipe)'
                          : 'output size not reported'
                  }
                >
                  {out() ? formatBytes(out()!) : ''}
                </td>
              </tr>
            );
          }}
        </For>
      </tbody>
    </table>
  );
}

/** The output with the stderr gutter (`!`) and a local `… +N lines` (FST-27). */
export function PipelineOutput(props: { text: string; clamp?: number }): JSX.Element {
  const [all, setAll] = createSignal(false);
  const lines = () => (props.text ? props.text.replace(/\n+$/, '').split('\n') : []);
  const clamp = () => props.clamp ?? 12;
  const shown = () => (all() ? lines() : lines().slice(0, clamp()));
  const more = () => lines().length - shown().length;
  return (
    <Show when={lines().length}>
      <div class="fd-output fd-pipeline" data-testid="fd-output">
        <div class="fd-output-body">
          <For each={shown()}>
            {line => {
              const err = isStderrLine(line);
              return (
                <div class="fd-output-line" data-stderr={err ? '' : undefined}>
                  <span class="fd-gutter" aria-label={err ? 'stderr' : undefined}>
                    {err ? '!' : ''}
                  </span>
                  <span class="fd-output-text">{line || ' '}</span>
                </div>
              );
            }}
          </For>
        </div>
        <Show when={more() > 0 || all()}>
          <button type="button" class="fd-more" onClick={() => setAll(v => !v)}>
            {all() ? 'less' : `… +${more()} lines`}
          </button>
        </Show>
      </div>
    </Show>
  );
}

export interface PipelineViewProps {
  item: Pick<FeedItem, 'pipeline' | 'exitCode' | 'output' | 'state'>;
  layout?: 'inline' | 'stages';
  /** Show the output under the stages (default true). */
  showOutput?: boolean;
  class?: string;
}

export function PipelineView(props: PipelineViewProps) {
  const exit = () =>
    props.item.exitCode !== undefined
      ? props.item.exitCode === 0
        ? 'exit 0 · ok'
        : `exit ${props.item.exitCode}`
      : props.item.state === 'running'
        ? 'running'
        : 'exit not reported';
  return (
    <Show when={props.item.pipeline}>
      {pipeline => (
        <div
          data-testid="fd-pipeline"
          data-source={pipeline().source}
          data-layout={props.layout ?? 'stages'}
          class={`fd-pipeline${props.class ? ` ${props.class}` : ''}`}
        >
          <Show
            when={(props.layout ?? 'stages') === 'stages'}
            fallback={<InlineLine pipeline={pipeline()} />}
          >
            <StageRows pipeline={pipeline()} />
          </Show>
          <div class="fd-pipeline-foot">
            <span
              class="fd-status"
              data-status={
                props.item.exitCode === undefined
                  ? props.item.state === 'running'
                    ? 'running'
                    : 'unknown'
                  : props.item.exitCode === 0
                    ? 'success'
                    : 'failure'
              }
            >
              overall {exit()}
            </span>
            <span>
              {pipeline().stages.length} stages
              {pipeline().stages.some(s => s.skipped)
                ? ` · ${pipeline().stages.filter(s => s.skipped).length} skipped`
                : ''}
            </span>
            <Show when={pipeline().source === 'parsed'}>
              <span data-testid="fd-pipeline-parsed">
                stage results not reported by the agent; overall exit shown
              </span>
            </Show>
          </div>
          <Show when={props.showOutput !== false}>
            <PipelineOutput text={props.item.output} />
          </Show>
        </div>
      )}
    </Show>
  );
}

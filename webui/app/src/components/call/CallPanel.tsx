/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call in progress (Voice-Channel.md, "WebUI And Desktop Voice
 * Surfaces"): the call state, the microphone's state always visible, the
 * spoken transcript apart from the agent's findings, the brief as a panel
 * for the whole call, and the decisions confirmed by read-back.
 *
 * For the staged demo (VUC-D1) it also shows what the operator asked to
 * judge: the per-turn latency (end of speech to the first audible reply, or
 * to the finding) with the median reply, and the brief beside the
 * transcript so each answer can be checked against its facts.
 */

import { For, Show, createMemo } from 'solid-js';

import { format, t, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';
import { formatDecimal } from '~/lib/voice/number-format';

export type CallPanelEntry =
  | {
      type: 'transcript';
      role: 'user' | 'assistant';
      turn: number;
      text: string;
      interrupted?: boolean;
    }
  | { type: 'finding'; turn: number; text: string };

/** The thinking assistant on one turn (the call server's `brain` events). */
export interface CallPanelBrainRow {
  turn: number;
  state: 'asked' | 'finding' | 'nothing' | 'dropped' | 'failed';
  question?: string;
  text?: string;
  secs?: number;
  status?: string;
}

export interface CallPanelTiming {
  turn: number;
  what: 'opening' | 'reply' | 'finding';
  secs: number;
}

export interface CallPanelProps {
  state: string;
  endedReason?: string | undefined;
  talker: string;
  /** The talker's label as the server offers it; the built-in names otherwise. */
  talkerLabel?: string;
  entries: CallPanelEntry[];
  /** Its activity per turn; findings without a row (older servers) are listed after it. */
  brain?: CallPanelBrainRow[];
  timings: CallPanelTiming[];
  decisions: { turn: number; text: string }[];
  brief: string;
  /** Show the prototype-talker disclaimer banner (default: true). */
  prototype?: boolean;
  onHangup: () => void;
}

const TALKERS: Record<string, Msg> = {
  // Model names: the technical description stays as the server spells it.
  // No host name: this bundle ships inside `ah`, and the release refuses
  // internal fleet names in it (scripts/release-fleet-names.txt).
  minicpm: verbatim('MiniCPM-o speech-to-speech'),
  cascade: t`Cascaded: Whisper → Qwen → Kokoro`,
};

const BRAIN_STATES: Record<string, Msg> = {
  asked: t`Thinking…`,
  finding: t({ ctx: 'noun' })`Finding`,
  nothing: t`Nothing to add`,
  dropped: t`Dropped (the conversation moved on)`,
  failed: t`Failed`,
};

const STATES: Record<string, Msg> = {
  connecting: t`Connecting`,
  connected: t`Connected`,
  listening: t`Listening`,
  'user-speaking': t`You are speaking`,
  thinking: t`Thinking`,
  'assistant-speaking': t`Speaking`,
  interrupted: t`Interrupted`,
  ended: t`Call ended`,
};

const ENDED: Record<string, Msg> = {
  user_requested: t`You ended the call.`,
  client_closed: t`You hung up.`,
  agent_completed: t`The agent completed the call.`,
  max_duration: t`The call reached its maximum duration.`,
  transport_lost: t`The connection was lost.`,
};

/** The kind of a timed turn, shown in the timings table. */
const TIMING_KINDS: Record<CallPanelTiming['what'], Msg> = {
  opening: t({ ctx: 'call timing kind' })`opening`,
  reply: t({ ctx: 'call timing kind' })`reply`,
  finding: t({ ctx: 'call timing kind' })`finding`,
};

/** The call's end, in words: a known reason, or the server's reason code. */
function endedText(reason: string | undefined): string {
  const known = ENDED[reason ?? ''];
  if (known) return format(known);
  const code = reason ?? 'unknown';
  return format(
    t({ comment: 'code is the server end-reason identifier' })`The call ended (${code}).`,
  );
}

function talkerText(props: CallPanelProps): string {
  if (props.talkerLabel) return props.talkerLabel;
  const known = TALKERS[props.talker];
  return known ? format(known) : props.talker;
}

function turnLabel(turn: number): Msg {
  return t({ comment: 'turn is the conversation turn number' })`turn ${turn}`;
}

function talkerLine(talker: string): Msg {
  return t({ comment: 'talker is the speech model that voices the call' })`Talker: ${talker}`;
}

function medianReplyLine(secs: string): Msg {
  return t({ comment: 'secs is a duration such as 1.25 s, or a dash' })`Median reply: ${secs}`;
}

/** Seconds with two decimals and their unit, in the interface language ("1.25 s"). */
export function formatSecs(value: number): string {
  const secs = formatDecimal(value, 2);
  return format(t({ comment: 'secs is a number of seconds; s is the unit' })`${secs} s`);
}

export function median(values: number[]): number | null {
  if (values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 ? sorted[mid]! : (sorted[mid - 1]! + sorted[mid]!) / 2;
}

export function CallPanel(props: CallPanelProps) {
  const ended = () => props.state === 'ended';
  const transcript = createMemo(() => props.entries.filter(e => e.type === 'transcript'));
  const brain = () => props.brain ?? [];
  // Findings spoken on a turn with no activity row (a server without `brain` events).
  const findings = createMemo(() =>
    props.entries.filter(e => e.type === 'finding' && !brain().some(b => b.turn === e.turn)),
  );
  const medianReply = createMemo(() =>
    median(props.timings.filter(timing => timing.what === 'reply').map(timing => timing.secs)),
  );

  return (
    <section
      class="w-full space-y-4"
      data-testid="call-panel"
      aria-label={format(t`Call in progress`)}
    >
      <header class="flex flex-wrap items-center gap-3 rounded-lg border border-default bg-surface-card p-3">
        <span class="font-semibold text-primary" data-testid="call-state">
          {STATES[props.state] ? format(STATES[props.state]!) : props.state}
        </span>
        <span
          class={`rounded px-2 py-0.5 text-xs font-semibold ${ended() ? 'bg-surface-page text-muted' : 'bg-status-error text-white'}`}
          data-testid="call-mic"
          aria-live="polite"
        >
          {ended() ? format(t`Microphone off`) : format(t`Microphone on`)}
        </span>
        <span class="text-xs text-secondary" data-testid="call-talker">
          {format(talkerLine(talkerText(props)))}
        </span>
        <Show when={!ended()}>
          <button
            type="button"
            class="ms-auto rounded-md bg-status-error px-3 py-2 text-sm font-semibold text-white"
            onClick={() => props.onHangup()}
          >
            {format(t`Hang up`)}
          </button>
        </Show>
      </header>
      <Show when={props.prototype ?? true}>
        <p class="text-xs text-muted" data-testid="call-prototype-disclaimer">
          {format(
            t`Prototype talker: it may state details the brief does not back. Check its answers against the brief.`,
          )}
        </p>
      </Show>
      <Show when={ended()}>
        <p class="text-sm font-medium text-primary" data-testid="call-ended">
          {endedText(props.endedReason)}
        </p>
      </Show>
      <div class="grid gap-4 lg:grid-cols-2">
        <div class="space-y-3">
          <div class="rounded-lg border border-default p-3" data-testid="call-findings">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              {format(t`From the thinking assistant`)}
            </h3>
            <Show when={brain().length === 0 && findings().length === 0}>
              <p class="text-xs text-muted">{format(t`Not asked yet.`)}</p>
            </Show>
            <For each={brain()}>
              {row => (
                <div class="mb-1 text-sm" data-testid="call-brain-row">
                  <span class="text-xs text-muted">{format(turnLabel(row.turn))}</span>{' '}
                  <Show when={row.question}>
                    <span class="text-xs text-secondary" dir="auto">
                      “{row.question}”
                    </span>{' '}
                  </Show>
                  <span class="font-medium">
                    {BRAIN_STATES[row.state] ? format(BRAIN_STATES[row.state]!) : row.state}
                  </span>
                  <Show when={row.secs !== undefined}>
                    <span class="text-xs text-muted"> ({formatSecs(row.secs!)})</span>
                  </Show>
                  <Show when={row.text}>
                    <p class="text-sm text-primary" dir="auto">
                      {row.text}
                    </p>
                  </Show>
                </div>
              )}
            </For>
            <For each={findings()}>
              {entry => (
                <p class="text-sm text-primary" dir="auto">
                  {entry.text}
                </p>
              )}
            </For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-transcript">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              {format(t({ ctx: 'call transcript heading' })`Spoken`)}
            </h3>
            <For each={transcript()}>
              {entry => (
                <p class="text-sm">
                  <span class="font-semibold">
                    {entry.type === 'transcript' && entry.role === 'user'
                      ? format(t({ ctx: 'transcript speaker' })`You:`)
                      : format(t({ ctx: 'transcript speaker' })`Agent:`)}{' '}
                  </span>
                  <span dir="auto">{entry.text}</span>
                  <Show when={entry.type === 'transcript' && entry.interrupted}>
                    <span class="text-xs text-muted"> {format(t`(interrupted)`)}</span>
                  </Show>
                </p>
              )}
            </For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-decisions">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              {format(t`Decisions (read back and confirmed)`)}
            </h3>
            <For each={props.decisions}>
              {d => (
                <p class="text-sm font-medium" dir="auto">
                  {d.text}
                </p>
              )}
            </For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-timings">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              {format(t`End of speech → first audible`)}
            </h3>
            <p class="text-sm" data-testid="call-median-reply">
              {format(medianReplyLine(medianReply() === null ? '—' : formatSecs(medianReply()!)))}
            </p>
            <table class="mt-2 w-full text-start text-xs">
              <tbody>
                <For each={props.timings}>
                  {timing => (
                    <tr>
                      <td>{format(turnLabel(timing.turn))}</td>
                      <td>
                        {TIMING_KINDS[timing.what]
                          ? format(TIMING_KINDS[timing.what])
                          : timing.what}
                      </td>
                      <td class="font-mono" dir="ltr">
                        {formatSecs(timing.secs)}
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        </div>
        <div class="rounded-lg border border-default p-3" data-testid="call-brief">
          <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
            {format(t`The call brief`)}
          </h3>
          <pre class="whitespace-pre-wrap text-xs text-primary" dir="auto">
            {props.brief}
          </pre>
        </div>
      </div>
    </section>
  );
}

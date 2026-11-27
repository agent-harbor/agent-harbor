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
  onHangup: () => void;
}

const TALKERS: Record<string, string> = {
  minicpm: 'MiniCPM-o speech-to-speech (gpu-server-002)',
  cascade: 'Cascaded: Whisper → Qwen → Kokoro',
};

const BRAIN_STATES: Record<string, string> = {
  asked: 'Thinking…',
  finding: 'Finding',
  nothing: 'Nothing to add',
  dropped: 'Dropped (the conversation moved on)',
  failed: 'Failed',
};

const STATES: Record<string, string> = {
  connecting: 'Connecting',
  connected: 'Connected',
  listening: 'Listening',
  'user-speaking': 'You are speaking',
  thinking: 'Thinking',
  'assistant-speaking': 'Speaking',
  interrupted: 'Interrupted',
  ended: 'Call ended',
};

const ENDED: Record<string, string> = {
  user_requested: 'You ended the call.',
  client_closed: 'You hung up.',
  agent_completed: 'The agent completed the call.',
  max_duration: 'The call reached its maximum duration.',
  transport_lost: 'The connection was lost.',
};

export const formatSecs = (secs: number) => `${secs.toFixed(2)} s`;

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
    median(props.timings.filter(t => t.what === 'reply').map(t => t.secs)),
  );

  return (
    <section class="w-full space-y-4" data-testid="call-panel" aria-label="Call in progress">
      <header class="flex flex-wrap items-center gap-3 rounded-lg border border-default bg-surface-card p-3">
        <span class="font-semibold text-primary" data-testid="call-state">
          {STATES[props.state] ?? props.state}
        </span>
        <span
          class={`rounded px-2 py-0.5 text-xs font-semibold ${ended() ? 'bg-surface-page text-muted' : 'bg-status-error text-white'}`}
          data-testid="call-mic"
          aria-live="polite"
        >
          {ended() ? 'Microphone off' : 'Microphone on'}
        </span>
        <span class="text-xs text-secondary" data-testid="call-talker">
          Talker: {props.talkerLabel || TALKERS[props.talker] || props.talker}
        </span>
        <Show when={!ended()}>
          <button
            type="button"
            class="ml-auto rounded-md bg-status-error px-3 py-2 text-sm font-semibold text-white"
            onClick={() => props.onHangup()}
          >
            Hang up
          </button>
        </Show>
      </header>
      <p class="text-xs text-muted">
        Prototype talker: it may state details the brief does not back. Check its answers against
        the brief.
      </p>
      <Show when={ended()}>
        <p class="text-sm font-medium text-primary" data-testid="call-ended">
          {ENDED[props.endedReason ?? ''] ?? `The call ended (${props.endedReason ?? 'unknown'}).`}
        </p>
      </Show>
      <div class="grid gap-4 lg:grid-cols-2">
        <div class="space-y-3">
          <div class="rounded-lg border border-default p-3" data-testid="call-findings">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              From the thinking assistant
            </h3>
            <Show when={brain().length === 0 && findings().length === 0}>
              <p class="text-xs text-muted">Not asked yet.</p>
            </Show>
            <For each={brain()}>
              {row => (
                <div class="mb-1 text-sm" data-testid="call-brain-row">
                  <span class="text-xs text-muted">turn {row.turn}</span>{' '}
                  <Show when={row.question}>
                    <span class="text-xs text-secondary">“{row.question}”</span>{' '}
                  </Show>
                  <span class="font-medium">{BRAIN_STATES[row.state] ?? row.state}</span>
                  <Show when={row.secs !== undefined}>
                    <span class="text-xs text-muted"> ({formatSecs(row.secs!)})</span>
                  </Show>
                  <Show when={row.text}>
                    <p class="text-sm text-primary">{row.text}</p>
                  </Show>
                </div>
              )}
            </For>
            <For each={findings()}>{entry => <p class="text-sm text-primary">{entry.text}</p>}</For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-transcript">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">Spoken</h3>
            <For each={transcript()}>
              {entry => (
                <p class="text-sm">
                  <span class="font-semibold">
                    {entry.type === 'transcript' && entry.role === 'user' ? 'You' : 'Agent'}:{' '}
                  </span>
                  {entry.text}
                  <Show when={entry.type === 'transcript' && entry.interrupted}>
                    <span class="text-xs text-muted"> (interrupted)</span>
                  </Show>
                </p>
              )}
            </For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-decisions">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              Decisions (read back and confirmed)
            </h3>
            <For each={props.decisions}>{d => <p class="text-sm font-medium">{d.text}</p>}</For>
          </div>
          <div class="rounded-lg border border-default p-3" data-testid="call-timings">
            <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">
              End of speech → first audible
            </h3>
            <p class="text-sm" data-testid="call-median-reply">
              Median reply: {medianReply() === null ? '—' : formatSecs(medianReply()!)}
            </p>
            <table class="mt-2 w-full text-left text-xs">
              <tbody>
                <For each={props.timings}>
                  {t => (
                    <tr>
                      <td>turn {t.turn}</td>
                      <td>{t.what}</td>
                      <td class="font-mono">{formatSecs(t.secs)}</td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </div>
        </div>
        <div class="rounded-lg border border-default p-3" data-testid="call-brief">
          <h3 class="mb-2 text-xs font-semibold uppercase text-secondary">The call brief</h3>
          <pre class="whitespace-pre-wrap text-xs text-primary">{props.brief}</pre>
        </div>
      </div>
    </section>
  );
}

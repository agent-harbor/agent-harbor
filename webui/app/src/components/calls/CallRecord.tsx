/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call after it ended, as its page `/calls/{id}` shows it
 * (specs/WebUI-PRD.md WCALL-AREQ7: "afterwards: its transcript, its brief and
 * its verdict review"), from the hub's record of it, so a restart keeps it:
 *
 * - its title, time, outcome, the surface that answered and its duration;
 * - its Why now (an urgent call) or situation;
 * - its verdict review: each verdict with its confidence (a low one first),
 *   its state and its text, and Confirm, Edit and Discard while it waits
 *   (the call panel's {@link VerdictCard}, WCALL-AREQ5);
 * - the brief it was placed with, the call's context;
 * - the transcript, the user's turns and Harbor's.
 *
 * The verdict and the brief are the engine's Markdown, rendered with their
 * headings under this page's section headings.
 */

import { For, Show, type JSX } from 'solid-js';

import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import type { CallVerdict, CallVerdictAction } from '~/lib/voice/calls/call';
import { OUTCOME_LABEL, formatDurationWords } from '~/lib/voice/calls/history';
import { demoteHeadings } from '~/lib/voice/calls/markdown-headings';

import { VerdictCard, orderVerdicts } from './VerdictCard';

export interface CallRecordProps {
  record: VoiceCallRecord;
  /** A call's time, as shown; default: the browser's date and time. */
  formatTime?: ((at: Date) => string) | undefined;
  /** Answers one of the call's verdicts; absent where they cannot be answered. */
  onAnswerVerdict?:
    | ((n: number, action: CallVerdictAction, text?: string) => Promise<void>)
    | undefined;
  /** The number of the verdict whose answer is on its way. */
  verdictBusy?: number | undefined;
  /** The last answer was refused: why. */
  verdictError?: string | undefined;
}

/** The section headings are h2s: what the engine wrote starts below them. */
const UNDER_SECTION = 2;

function duration(record: VoiceCallRecord): string | undefined {
  const answered = record.answeredAt ? Date.parse(record.answeredAt) : NaN;
  const ended = record.endedAt ? Date.parse(record.endedAt) : NaN;
  return Number.isNaN(answered) || Number.isNaN(ended)
    ? undefined
    : formatDurationWords(ended - answered);
}

/** The record's verdicts as the review shows them. */
function verdicts(record: VoiceCallRecord): CallVerdict[] {
  return orderVerdicts(
    record.verdicts.map(verdict => ({
      n: verdict.n,
      state: verdict.state,
      text: verdict.text,
      confidence: verdict.confidence?.level,
      confidenceTurns: verdict.confidence?.turns,
    })),
  );
}

export function CallRecord(props: CallRecordProps): JSX.Element {
  const record = () => props.record;
  const when = () => {
    const at = new Date(record().rangAt);
    return props.formatTime
      ? props.formatTime(at)
      : at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  };
  const outcome = () => {
    const words = record().outcome
      ? (OUTCOME_LABEL[record().outcome!] ?? record().outcome!)
      : 'Ringing';
    return record().answeredOn ? `${words} from ${record().answeredOn}` : words;
  };
  const facts = () => [when(), outcome(), duration(record())].filter(Boolean).join(' · ');
  const detail = () =>
    (record().kind === 'urgent_call' ? record().whyNow : undefined) ?? record().situation;
  // A verdict is answered through the call the record names.
  const onAnswer = () => (record().callId ? props.onAnswerVerdict : undefined);
  return (
    <article class="mx-auto w-full max-w-3xl space-y-6" data-testid="call-record">
      <header class="space-y-1">
        <h1 class="text-xl font-bold text-primary">{record().title}</h1>
        <p class="text-sm text-primary" data-testid="call-record-facts">
          {facts()}
        </p>
        <Show when={detail()}>{text => <p class="text-sm text-secondary">{text()}</p>}</Show>
      </header>

      <section aria-label="Verdict" class="space-y-3" data-testid="call-record-verdicts">
        <h2 class="text-lg font-bold text-primary">Verdict</h2>
        <Show
          when={record().verdicts.length > 0}
          fallback={<p class="text-sm text-secondary">No verdict was written.</p>}
        >
          <For each={verdicts(record())}>
            {verdict => (
              <VerdictCard
                verdict={verdict}
                many={record().verdicts.length > 1}
                under={UNDER_SECTION}
                busy={props.verdictBusy !== undefined}
                onAnswer={onAnswer()}
              />
            )}
          </For>
        </Show>
        <Show when={props.verdictError}>
          {message => (
            <p class="text-sm text-status-error" role="alert" data-testid="call-verdict-error">
              Could not answer the verdict: {message()}
            </p>
          )}
        </Show>
      </section>

      <Show when={record().brief}>
        {brief => (
          <section aria-label="Brief" class="space-y-2">
            <h2 class="text-lg font-bold text-primary">Brief</h2>
            <Markdown
              source={demoteHeadings(brief(), UNDER_SECTION)}
              class="text-sm text-primary"
              testId="call-record-brief"
            />
          </section>
        )}
      </Show>

      <section aria-label="Transcript" class="space-y-2" data-testid="call-record-transcript">
        <h2 class="text-lg font-bold text-primary">Transcript</h2>
        <Show
          when={record().transcript.length > 0}
          fallback={
            <p class="text-sm text-secondary">
              {record().outcome === 'answered'
                ? 'No words were recorded.'
                : 'No transcript: the call was not answered.'}
            </p>
          }
        >
          <ol class="space-y-3">
            <For each={record().transcript}>
              {turn => (
                <li data-testid="call-record-turn" data-role={turn.role}>
                  <span class="block text-sm font-semibold text-primary">
                    {turn.role === 'user' ? 'You' : 'Harbor'}
                  </span>
                  <span class="text-sm text-primary">{turn.text}</span>
                </li>
              )}
            </For>
          </ol>
        </Show>
      </section>
    </article>
  );
}

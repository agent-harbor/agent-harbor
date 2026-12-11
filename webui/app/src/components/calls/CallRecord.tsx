/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A call after it ended, as its page `/calls/{id}` shows it
 * (specs/WebUI-PRD.md WCALL-AREQ7: "afterwards: its transcript, its brief and
 * its verdict review"), from the hub's record of it, so a restart keeps it:
 *
 * - its title, time, outcome, duration and the surface that answered;
 * - its Why now (an urgent call) or situation;
 * - each verdict, with its state, any confidence (a low one first), and its text;
 * - the transcript, the user's turns and Harbor's;
 * - the brief it was placed with.
 *
 * It shows the record only; a verdict still to confirm is reviewed in the
 * call panel's review while the hub keeps the call.
 */

import { For, Show, type JSX } from 'solid-js';

import type { VoiceCallRecord } from '@agent-harbor/rest-client';

import { OUTCOME_LABEL, VERDICT_LABEL, formatDuration } from '~/lib/voice/calls/history';

export interface CallRecordProps {
  record: VoiceCallRecord;
  /** A call's time, as shown; default: the browser's date and time. */
  formatTime?: ((at: Date) => string) | undefined;
}

function duration(record: VoiceCallRecord): string | undefined {
  const answered = record.answeredAt ? Date.parse(record.answeredAt) : NaN;
  const ended = record.endedAt ? Date.parse(record.endedAt) : NaN;
  return Number.isNaN(answered) || Number.isNaN(ended)
    ? undefined
    : formatDuration(ended - answered);
}

export function CallRecord(props: CallRecordProps): JSX.Element {
  const record = () => props.record;
  const when = () => {
    const at = new Date(record().rangAt);
    return props.formatTime
      ? props.formatTime(at)
      : at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  };
  const facts = () =>
    [
      when(),
      record().outcome ? (OUTCOME_LABEL[record().outcome!] ?? record().outcome) : 'Ringing',
      duration(record()) ? `Duration ${duration(record())}` : undefined,
      record().answeredOn ? `on ${record().answeredOn}` : undefined,
    ]
      .filter(Boolean)
      .join(' · ');
  const detail = () =>
    (record().kind === 'urgent_call' ? record().whyNow : undefined) ?? record().situation;
  return (
    <article class="mx-auto w-full max-w-3xl space-y-6" data-testid="call-record">
      <header class="space-y-1">
        <h1 class="text-xl font-bold text-primary">{record().title}</h1>
        <p class="text-sm text-primary" data-testid="call-record-facts">
          {facts()}
        </p>
        <Show when={detail()}>{text => <p class="text-sm text-secondary">{text()}</p>}</Show>
      </header>

      <section aria-label="Verdicts" class="space-y-3" data-testid="call-record-verdicts">
        <h2 class="text-lg font-bold text-primary">Verdict</h2>
        <Show
          when={record().verdicts.length > 0}
          fallback={<p class="text-sm text-secondary">No verdict was written.</p>}
        >
          <For each={record().verdicts}>
            {verdict => (
              <div class="space-y-1" data-testid="call-record-verdict">
                <p class="text-sm font-semibold text-primary">
                  {record().verdicts.length > 1 ? `Verdict ${verdict.n} · ` : ''}
                  {VERDICT_LABEL[verdict.state] ?? verdict.state}
                </p>
                <Show when={verdict.confidence}>
                  {confidence => (
                    <p class="text-sm text-primary" data-testid="call-record-confidence">
                      <Show when={confidence().level === 'low'}>
                        <span aria-hidden="true">⚠</span>{' '}
                      </Show>
                      {confidence().level[0]!.toUpperCase() + confidence().level.slice(1)}{' '}
                      confidence
                      {confidence().turns.length ? ` · turns ${confidence().turns.join(', ')}` : ''}
                    </p>
                  )}
                </Show>
                <Show when={verdict.text}>
                  {text => <p class="whitespace-pre-wrap text-sm text-primary">{text()}</p>}
                </Show>
              </div>
            )}
          </For>
        </Show>
      </section>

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
          <ol class="space-y-2">
            <For each={record().transcript}>
              {turn => (
                <li data-testid="call-record-turn" data-role={turn.role}>
                  <span class="block text-xs font-semibold uppercase tracking-wide text-secondary">
                    {turn.role === 'user' ? 'You' : 'Harbor'}
                  </span>
                  <span class="text-sm text-primary">{turn.text}</span>
                </li>
              )}
            </For>
          </ol>
        </Show>
      </section>

      <Show when={record().brief}>
        {brief => (
          <section aria-label="Brief" class="space-y-2" data-testid="call-record-brief">
            <h2 class="text-lg font-bold text-primary">Brief</h2>
            <p class="whitespace-pre-wrap text-sm text-primary">{brief()}</p>
          </section>
        )}
      </Show>
    </article>
  );
}

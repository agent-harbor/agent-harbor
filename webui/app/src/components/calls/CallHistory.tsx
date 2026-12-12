/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call history (specs/WebUI-PRD.md WCALL-AREQ7), `/calls`: the user's
 * urgent calls apart from their call requests, newest first. Each call shows
 * its time, its Why now or situation, its outcome, its duration, its
 * decisions and its verdict's state, and opens its page (`/calls/{id}`). An
 * answered urgent call that has ended asks "Was this urgent?" once, until it
 * is marked; a marked one says how.
 *
 * The rows come from `lib/voice/calls/history.ts`; this component only shows
 * them, and hands a mark to `onMark`.
 */

import { For, Show, type JSX } from 'solid-js';

import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';
import type { VoiceUrgentMark } from '@agent-harbor/rest-client';

import { type History, type HistoryRow } from '~/lib/voice/calls/history';

export interface CallHistoryProps {
  history: History;
  /** The user's "was this urgent?" mark of an urgent call. */
  onMark: (id: string, mark: VoiceUrgentMark) => void;
  /** The call whose mark is on its way to the hub. */
  marking?: string | undefined;
  /** A call's time, as shown; default: the browser's date and time. */
  formatTime?: ((at: Date) => string) | undefined;
}

const button =
  'inline-flex min-h-9 items-center rounded-md border border-border-interactive px-3 text-sm font-medium text-primary focus-ring disabled:opacity-50';

function Row(props: {
  row: HistoryRow;
  onMark: CallHistoryProps['onMark'];
  marking: string | undefined;
  formatTime: (at: Date) => string;
}): JSX.Element {
  // Independent facts about the call, each its own message, joined as a list.
  const facts = () => {
    const duration = props.row.duration;
    const count = props.row.decisions;
    const verdict = props.row.verdict;
    return [
      props.row.outcome,
      duration ? format(t({ comment: 'duration such as 4:30' })`Duration ${duration}`) : undefined,
      count > 0 ? format(tn('{$count} decision', '{$count} decisions', { count })) : undefined,
      verdict && props.row.verdictState !== 'to_confirm'
        ? format(
            t({ comment: 'verdict is the verdict state, e.g. Confirmed' })`Verdict: ${verdict}`,
          )
        : undefined,
    ]
      .filter(Boolean)
      .join(' · ');
  };
  return (
    <li
      class="space-y-1 border-b border-default py-3 last:border-b-0"
      data-testid="call-history-row"
      data-id={props.row.id}
    >
      <a
        href={`/calls/${encodeURIComponent(props.row.id)}`}
        class="font-semibold text-primary hover:underline focus-ring"
        dir="auto"
      >
        {props.row.title}
      </a>
      <p class="text-sm text-secondary">
        <time datetime={props.row.rangAt.toISOString()}>{props.formatTime(props.row.rangAt)}</time>
        <Show when={props.row.detail}>
          {detail => (
            <>
              {' · '}
              <span dir="auto">{detail()}</span>
            </>
          )}
        </Show>
      </p>
      <p class="text-sm text-primary" data-testid="call-history-facts">
        {facts()}
      </p>
      <Show when={props.row.verdictState === 'to_confirm'}>
        <p class="text-sm font-semibold text-primary" data-testid="call-history-to-confirm">
          <span aria-hidden="true">⚠</span> {format(t`Verdict to confirm`)}
        </p>
      </Show>
      <Show when={props.row.askMark}>
        <div
          role="group"
          aria-label={format(t`Was this urgent?`)}
          class="flex items-center gap-2 pt-1"
          data-testid="call-history-ask-mark"
        >
          <span class="text-sm text-primary">{format(t`Was this urgent?`)}</span>
          <button
            type="button"
            class={button}
            disabled={props.marking === props.row.id}
            onClick={() => props.onMark(props.row.id, 'yes')}
          >
            {format(t`Yes`)}
          </button>
          <button
            type="button"
            class={button}
            disabled={props.marking === props.row.id}
            onClick={() => props.onMark(props.row.id, 'no')}
          >
            {format(t`No`)}
          </button>
        </div>
      </Show>
      <Show when={props.row.mark}>
        {mark => (
          <p class="text-sm text-secondary" data-testid="call-history-mark">
            {mark() === 'yes'
              ? format(t`You marked it urgent`)
              : format(t`You marked it not urgent`)}
          </p>
        )}
      </Show>
    </li>
  );
}

function Group(props: {
  title: Msg;
  empty: Msg;
  rows: HistoryRow[];
  testId: string;
  onMark: CallHistoryProps['onMark'];
  marking: string | undefined;
  formatTime: (at: Date) => string;
}): JSX.Element {
  return (
    <section aria-label={format(props.title)} class="space-y-2" data-testid={props.testId}>
      <h2 class="text-lg font-bold text-primary">{format(props.title)}</h2>
      <Show
        when={props.rows.length > 0}
        fallback={<p class="text-sm text-secondary">{format(props.empty)}</p>}
      >
        <ol>
          <For each={props.rows}>
            {row => (
              <Row
                row={row}
                onMark={props.onMark}
                marking={props.marking}
                formatTime={props.formatTime}
              />
            )}
          </For>
        </ol>
      </Show>
    </section>
  );
}

export function CallHistory(props: CallHistoryProps): JSX.Element {
  const formatTime = (at: Date) =>
    props.formatTime
      ? props.formatTime(at)
      : at.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
  return (
    <div class="mx-auto w-full max-w-3xl space-y-6" data-testid="call-history">
      <Show
        when={props.history.urgent.length + props.history.requests.length > 0}
        fallback={
          <p class="text-sm text-secondary" data-testid="call-history-empty">
            {format(t`No calls yet.`)}
          </p>
        }
      >
        <Group
          title={t`Urgent calls`}
          empty={t`No urgent calls yet.`}
          rows={props.history.urgent}
          testId="call-history-urgent"
          onMark={props.onMark}
          marking={props.marking}
          formatTime={formatTime}
        />
        <Group
          title={t`Call requests`}
          empty={t`No call requests yet.`}
          rows={props.history.requests}
          testId="call-history-requests"
          onMark={props.onMark}
          marking={props.marking}
          formatTime={formatTime}
        />
      </Show>
    </div>
  );
}

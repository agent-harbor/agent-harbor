/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered question's row in the feed (specs/Design-System/WebUI/feedback.md
 * FB-20, FB-37): authored by whoever answered it — "You" in the viewer's
 * author colour, otherwise that operator's name in the `operator` colour —
 * then the question's title, the answer and the time; two lines collapsed.
 * A form's answer is "Form answered" with a one-line summary and an expand
 * control for its JSON. The row model is `viewmodel/answered-question-vm.ts`.
 *
 * Type and size are the feed's own work line's (FB-37; activity-feed.css
 * `.af-line`: 24 px high, 13 px), so two lines are 48 px; the time is the
 * feed's `FeedTime`, shown on hover and focus like every row's (FST-21).
 */

import { Show, createSignal, type JSX } from 'solid-js';

import { FeedTime } from '@agent-harbor/webui-shared/components/activity-feed/FeedTime';
import { PersonMark, authorColor } from '@agent-harbor/webui-shared/components/activity-feed/marks';
import type { FeedItem } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

import type { AnsweredQuestionRow as AnsweredQuestionRowModel } from '../../viewmodel/answered-question-vm';

export interface AnsweredQuestionRowProps {
  row: AnsweredQuestionRowModel;
  /** The feed item standing for the row: its time and the time's tooltip. */
  item: Pick<FeedItem, 'timeLabel' | 'timeTitle' | 'startMs'>;
  /** The feed's newest row: its time always shows (FST-21). */
  newest?: boolean;
}

export function AnsweredQuestionRow(props: AnsweredQuestionRowProps): JSX.Element {
  const [jsonOpen, setJsonOpen] = createSignal(false);
  const author = () => props.row.author;
  const person = () => author().role === 'self' || author().role === 'operator';
  const name = () => (author().role === 'self' ? 'You' : author().name);
  const color = () => authorColor(author());
  const jsonId = () => `answered-json-${props.row.request.id}`;
  return (
    <div
      data-answered-question={props.row.request.id}
      data-author={author().role}
      data-testid="answered-question-row"
      class="flex min-w-0 flex-col text-[13px]"
      style={{ '--af-author': color() }}
    >
      <div class="flex h-6 min-w-0 items-center gap-1.5">
        <Show when={person()} fallback={<span class="shrink-0 text-secondary">Answered</span>}>
          <PersonMark author={author()} />
          <span
            data-answered-by
            class="max-w-[40%] shrink-0 truncate font-medium"
            style={{ color: color() }}
            title={author().id ?? name()}
          >
            {name()}
          </span>
          <span class="shrink-0 text-secondary">answered</span>
        </Show>
        <span class="min-w-0 truncate text-heading" title={props.row.request.question}>
          {props.row.request.question}
        </span>
        <span class="ml-auto shrink-0 pl-2">
          <FeedTime item={props.item} newest={props.newest ?? false} short />
        </span>
      </div>
      <div class="flex h-6 min-w-0 items-center gap-1.5" classList={{ 'pl-6': person() }}>
        <span
          data-answer
          class="min-w-0 truncate text-primary"
          classList={{ 'shrink-0': props.row.answer.form !== undefined }}
          title={props.row.answer.text}
        >
          {props.row.answer.text}
        </span>
        <Show when={props.row.answer.form}>
          {form => (
            <span class="min-w-0 truncate text-secondary" title={form().summary}>
              {form().summary}
            </span>
          )}
        </Show>
        <Show when={props.row.answer.comment}>
          {comment => (
            <span data-answer-comment class="min-w-0 truncate text-secondary" title={comment()}>
              “{comment()}”
            </span>
          )}
        </Show>
        <Show when={props.row.answer.form}>
          <button
            type="button"
            class="ml-auto h-5 shrink-0 rounded-sm px-1.5 text-[12px] text-secondary hover:text-primary focus-visible:outline-2"
            aria-expanded={jsonOpen()}
            aria-controls={jsonId()}
            onClick={() => setJsonOpen(open => !open)}
          >
            {jsonOpen() ? 'Hide JSON' : 'Show JSON'}
          </button>
        </Show>
      </div>
      <Show when={jsonOpen() ? props.row.answer.form : undefined}>
        {form => (
          <pre
            id={jsonId()}
            data-answer-json
            class="mt-1 mb-1 max-h-60 overflow-auto rounded-sm bg-surface-inset p-2 font-mono text-[12px] text-primary"
            classList={{ 'ml-6': person() }}
          >
            {form().json}
          </pre>
        )}
      </Show>
    </div>
  );
}

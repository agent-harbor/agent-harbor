/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * An answered question's row in the feed (specs/Design-System/WebUI/feedback.md
 * FB-20, FB-37): authored by whoever answered it — "You" in the viewer's
 * author colour, otherwise that operator's name in the `operator` colour —
 * then the question's title, the answer and the time; at most two lines
 * collapsed. A form's answer is "Form answered" with a one-line summary and
 * an expand control for its JSON. The row model is
 * `viewmodel/answered-question-vm.ts`.
 */

import { Show, createSignal, type JSX } from 'solid-js';

import { PersonMark, authorColor } from '@agent-harbor/webui-shared/components/activity-feed/marks';

import type { AnsweredQuestionRow as AnsweredQuestionRowModel } from '../../viewmodel/answered-question-vm';

const CLOCK = new Intl.DateTimeFormat(undefined, {
  hour12: false,
  hour: '2-digit',
  minute: '2-digit',
});

export interface AnsweredQuestionRowProps {
  row: AnsweredQuestionRowModel;
  /** The full local date and time of the answer (the time's tooltip). */
  timeTitle?: string;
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
      class="flex min-w-0 flex-col gap-0.5 py-1 text-[13px] leading-5"
      style={{ '--af-author': color() }}
    >
      <div class="flex min-w-0 items-center gap-1.5">
        <Show when={person()}>
          <PersonMark author={author()} />
          <span data-answered-by class="shrink-0 font-medium" style={{ color: color() }}>
            {name()}
          </span>
          <span class="shrink-0 text-secondary">answered</span>
        </Show>
        <Show when={!person()}>
          <span class="shrink-0 text-secondary">Answered</span>
        </Show>
        <span class="min-w-0 truncate text-heading" title={props.row.request.question}>
          {props.row.request.question}
        </span>
        <Show when={props.row.atMs > 0}>
          <time
            class="ml-auto shrink-0 pl-2 text-[12px] text-muted tabular-nums"
            datetime={new Date(props.row.atMs).toISOString()}
            title={props.timeTitle}
          >
            {CLOCK.format(props.row.atMs)}
          </time>
        </Show>
      </div>
      <div class="flex min-w-0 items-center gap-1.5" classList={{ 'pl-6': person() }}>
        <span
          data-answer
          class="shrink-0 text-primary"
          classList={{ truncate: !props.row.answer.form }}
        >
          {props.row.answer.text}
        </span>
        <Show when={props.row.answer.form}>
          {form => (
            <>
              <span class="min-w-0 truncate text-secondary" title={form().summary}>
                {form().summary}
              </span>
              <button
                type="button"
                class="ml-auto h-6 shrink-0 rounded-sm px-1.5 text-[12px] text-secondary hover:text-primary focus-visible:outline-2"
                aria-expanded={jsonOpen()}
                aria-controls={jsonId()}
                onClick={() => setJsonOpen(open => !open)}
              >
                {jsonOpen() ? 'Hide JSON' : 'Show JSON'}
              </button>
            </>
          )}
        </Show>
      </div>
      <Show when={jsonOpen() ? props.row.answer.form : undefined}>
        {form => (
          <pre
            id={jsonId()}
            data-answer-json
            class="mt-1 max-h-60 overflow-auto rounded-sm bg-surface-inset p-2 font-mono text-[12px] text-primary"
            classList={{ 'ml-6': person() }}
          >
            {form().json}
          </pre>
        )}
      </Show>
    </div>
  );
}

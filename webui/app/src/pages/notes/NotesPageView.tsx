/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes`, the list of rough notes (specs/WebUI-PRD.md WNOTES-AREQ1): the
 * status choice, each note's time, surface, page in focus, transcript (or why
 * it has none), the secrets removed and its audio while kept, and Delete with
 * one confirmation. It reads only its ViewModel (WTA-AREQ6).
 */

import { A } from '@solidjs/router';
import { For, Match, Show, Switch, type JSX } from 'solid-js';

import { NOTE_STATUSES, type NoteStatus } from '../../lib/notes/notes-api';
import type { NoteRow, NotesPageVM } from './notes-page-vm';

const STATUS_LABEL: Record<NoteStatus, string> = {
  unreviewed: 'Unreviewed',
  reviewed: 'Reviewed',
  all: 'All',
};

// Controls are 44 px tall on a touch screen (WUI-PHONE-AREQ1's touch targets).
const control =
  'inline-flex min-h-8 items-center rounded-md px-3 text-[13px] font-semibold focus-ring pointer-coarse:min-h-[var(--touch-target)]';

function exactTime(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleString();
}

function NoteCard(props: { note: NoteRow; vm: NotesPageVM }): JSX.Element {
  const note = () => props.note;
  return (
    <li
      class="flex flex-col gap-2 rounded-md border border-default bg-surface-popup p-3"
      data-testid="notes-item"
      data-note-id={note().id}
    >
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-secondary">
        <time datetime={note().capturedAt} title={exactTime(note().capturedAt)}>
          {note().age}
          <span class="sr-only"> ({exactTime(note().capturedAt)})</span>
        </time>
        <span data-testid="notes-item-surface">{note().surface}</span>
        <Show when={note().context}>
          {context => (
            <A href={context()} class="truncate underline" data-testid="notes-item-context">
              {context()}
            </A>
          )}
        </Show>
        <Show when={note().redactions}>
          {text => <span data-testid="notes-item-redactions">{text()}</span>}
        </Show>
      </div>
      <Show
        when={note().failure === null}
        fallback={
          <p class="text-[13px] text-status-error" data-testid="notes-item-failed">
            Couldn't transcribe this note{note().failure ? `: ${note().failure}` : '.'}
          </p>
        }
      >
        <p class="whitespace-pre-line text-[13px] text-primary" data-testid="notes-item-transcript">
          {note().transcript}
        </p>
      </Show>
      <div class="flex flex-wrap items-center gap-2">
        <Show
          when={note().audioUrl}
          fallback={
            <span class="text-xs text-muted" data-testid="notes-item-no-audio">
              Audio no longer kept
            </span>
          }
        >
          {url => (
            <audio
              controls
              preload="none"
              src={url()}
              class="h-8 max-w-full"
              aria-label="Play the note"
              data-testid="notes-item-audio"
            />
          )}
        </Show>
        <span class="flex-1" />
        <Show
          when={props.vm.confirming() === note().id}
          fallback={
            <button
              type="button"
              class={`${control} border border-default text-primary`}
              onClick={() => props.vm.askDelete(note().id)}
              data-testid="notes-item-delete"
            >
              Delete
            </button>
          }
        >
          <span class="text-xs text-primary" role="alert">
            Delete this note and its audio?
          </span>
          <button
            type="button"
            class={`${control} bg-status-error text-white`}
            onClick={() => void props.vm.confirmDelete()}
            data-testid="notes-item-delete-confirm"
          >
            Delete
          </button>
          <button
            type="button"
            class={`${control} border border-default text-primary`}
            onClick={() => props.vm.cancelDelete()}
            data-testid="notes-item-delete-cancel"
          >
            Keep
          </button>
        </Show>
      </div>
      <Show when={props.vm.deleteError(note().id)}>
        {reason => (
          <p class="text-xs text-status-error" role="alert" data-testid="notes-item-delete-error">
            Could not delete this note: {reason()}
          </p>
        )}
      </Show>
    </li>
  );
}

export function NotesPageView(props: { vm: NotesPageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <main
      class="mx-auto flex h-full w-full max-w-3xl flex-col gap-3 overflow-y-auto p-4"
      data-testid="notes-page"
      data-state={vm.state()}
    >
      <header class="flex flex-wrap items-center gap-2">
        <h1 class="flex-1 text-lg font-semibold text-primary">Notes</h1>
        <A
          href="/notes/new?from=/notes"
          class={`${control} btn-primary`}
          data-testid="notes-record"
        >
          Record a note
        </A>
      </header>
      <div class="flex flex-wrap gap-1" role="group" aria-label="Which notes">
        <For each={NOTE_STATUSES}>
          {status => (
            <button
              type="button"
              class={`${control} border`}
              classList={{
                'border-brand text-brand': vm.status() === status,
                'border-default text-secondary': vm.status() !== status,
              }}
              aria-pressed={vm.status() === status}
              onClick={() => vm.choose(status)}
              data-testid={`notes-status-${status}`}
            >
              {STATUS_LABEL[status]}
            </button>
          )}
        </For>
      </div>
      <Switch>
        <Match when={vm.state() === 'loading'}>
          <p class="text-[13px] text-secondary" role="status" data-testid="notes-loading">
            Loading notes…
          </p>
        </Match>
        <Match when={vm.state() === 'error'}>
          <div class="flex flex-wrap items-center gap-2" role="alert" data-testid="notes-error">
            <p class="text-[13px] text-status-error">Could not read the notes: {vm.loadError()}</p>
            <button
              type="button"
              class={`${control} border border-default text-primary`}
              onClick={() => vm.reload()}
              data-testid="notes-retry"
            >
              Retry
            </button>
          </div>
        </Match>
        <Match when={vm.notes().length === 0}>
          <p class="text-[13px] text-secondary" data-testid="notes-empty">
            {vm.emptyText()}
          </p>
        </Match>
        <Match when={vm.notes().length > 0}>
          <ol class="flex flex-col gap-2" data-testid="notes-list">
            <For each={vm.notes()}>{note => <NoteCard note={note} vm={vm} />}</For>
          </ol>
        </Match>
      </Switch>
    </main>
  );
}

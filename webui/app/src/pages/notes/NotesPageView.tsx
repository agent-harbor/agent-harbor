/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/notes`, the list of rough notes (specs/WebUI-PRD.md WNOTES-AREQ1), drawn
 * as a browse page ("A browse page"): the shell the inbox page and the
 * workspace index share ({@link BrowsePageFrame}), with the status choice and
 * "Record a note" above the notes in the centre column, each note a card of
 * the shell's card list (one Tab stop; j / k, Enter, Escape), and the focused
 * note in full in the right sidebar ("Contents").
 *
 * A card shows the note's lines (time, surface, page in focus, secrets
 * removed), the first three lines of its transcript (or why it has none), its
 * audio and Delete with its one confirmation, so a phone, where the right
 * sidebar is hidden until a card opens it, can still play and delete a note
 * from the list. The right sidebar repeats them with the whole transcript.
 * The two regions' test ids differ (`notes-item-*` on a card,
 * `notes-contents-*` in the sidebar). It reads only its ViewModel (WTA-AREQ6).
 */

import { A } from '@solidjs/router';
import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import { BrowsePageFrame } from '../../components/browse-page/BrowsePageFrame';
import { CardList, CardListSkeleton } from '../../components/browse-page/CardList';
import { NOTE_STATUSES, type NoteStatus } from '../../lib/notes/notes-api';
import type { NoteRow, NotesPageVM } from './notes-page-vm';

const STATUS_LABEL: Record<NoteStatus, Msg> = {
  unreviewed: t({ ctx: 'notes filter' })`Unreviewed`,
  reviewed: t({ ctx: 'notes filter' })`Reviewed`,
  all: t({ ctx: 'notes filter' })`All`,
};

// Controls are 44 px tall on a touch screen (WUI-PHONE-AREQ1's touch targets).
const control =
  'inline-flex min-h-8 items-center rounded-md px-3 text-[13px] font-semibold focus-ring pointer-coarse:min-h-[var(--touch-target)]';

function exactTime(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? iso : date.toLocaleString();
}

/**
 * A control inside a card acts for itself: its click does not also reach the
 * card, whose click focuses the note and opens the right sidebar (on a phone,
 * a full-screen overlay that would cover the card's own confirmation).
 */
const own = (event: Event) => event.stopPropagation();

/** Where a note is drawn: a card of the list, or the right sidebar in full. */
type Region = 'item' | 'contents';

/** The note's lines: when, from where, the page in focus, the secrets removed. */
function NoteLines(props: { note: NoteRow; region: Region }): JSX.Element {
  const id = (part: string) => `notes-${props.region}-${part}`;
  return (
    <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-secondary">
      <time datetime={props.note.capturedAt} title={exactTime(props.note.capturedAt)}>
        {props.note.age}
        <span class="sr-only"> ({exactTime(props.note.capturedAt)})</span>
      </time>
      <span data-testid={id('surface')}>{props.note.surface}</span>
      <Show when={props.note.context}>
        {context => (
          <A
            href={context()}
            dir="ltr"
            class="min-w-0 truncate rounded underline focus-ring"
            onClick={own}
            data-testid={id('context')}
          >
            {context()}
          </A>
        )}
      </Show>
      <Show when={props.note.redactions}>
        {text => <span data-testid={id('redactions')}>{text()}</span>}
      </Show>
    </div>
  );
}

/** The transcript (three lines on a card, whole in the sidebar), or why there is none. */
function NoteText(props: { note: NoteRow; region: Region }): JSX.Element {
  const id = (part: string) => `notes-${props.region}-${part}`;
  return (
    <Show
      when={props.note.failure === null}
      fallback={
        <p class="text-[13px] text-status-error" data-testid={id('failed')}>
          {(() => {
            const reason = props.note.failure;
            return reason
              ? format(
                  t({
                    comment: 'reason is the transcription error the server reported',
                  })`Couldn't transcribe this note: ${reason}`,
                )
              : format(t`Couldn't transcribe this note.`);
          })()}
        </p>
      }
    >
      <p
        class="whitespace-pre-line text-[13px] leading-snug text-primary"
        classList={{ 'line-clamp-3': props.region === 'item' }}
        dir="auto"
        data-testid={id('transcript')}
      >
        {props.note.transcript}
      </p>
    </Show>
  );
}

/** The audio while it is kept, and Delete with its one confirmation and its failure. */
function NoteControls(props: { note: NoteRow; region: Region; vm: NotesPageVM }): JSX.Element {
  const id = (part: string) => `notes-${props.region}-${part}`;
  const note = () => props.note;
  return (
    <>
      <div class="flex flex-wrap items-center gap-2">
        <Show
          when={note().audioUrl}
          fallback={
            <span class="text-xs text-muted" data-testid={id('no-audio')}>
              {format(t`Audio no longer kept`)}
            </span>
          }
        >
          {url => (
            <audio
              controls
              preload="none"
              src={url()}
              class="h-8 max-w-full"
              aria-label={format(t`Play the note`)}
              onClick={own}
              data-testid={id('audio')}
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
              onClick={event => {
                own(event);
                props.vm.askDelete(note().id);
              }}
              data-testid={id('delete')}
            >
              {format(t({ ctx: 'verb' })`Delete`)}
            </button>
          }
        >
          <span class="text-xs text-primary" role="alert">
            {format(t`Delete this note and its audio?`)}
          </span>
          <button
            type="button"
            class={`${control} bg-status-error text-white`}
            onClick={event => {
              own(event);
              void props.vm.confirmDelete();
            }}
            data-testid={id('delete-confirm')}
          >
            {format(t({ ctx: 'verb' })`Delete`)}
          </button>
          <button
            type="button"
            class={`${control} border border-default text-primary`}
            onClick={event => {
              own(event);
              props.vm.cancelDelete();
            }}
            data-testid={id('delete-cancel')}
          >
            {format(t({ ctx: 'verb' })`Keep`)}
          </button>
        </Show>
      </div>
      <Show when={props.vm.deleteError(note().id)}>
        {reason => (
          <p class="text-xs text-status-error" role="alert" data-testid={id('delete-error')}>
            {(() => {
              const detail = reason();
              return format(
                t({
                  comment: 'detail is the error that stopped the delete',
                })`Could not delete this note: ${detail}`,
              );
            })()}
          </p>
        )}
      </Show>
    </>
  );
}

/** A card's contents (the card list draws its frame, the shared card surface). */
function NoteCard(props: { note: NoteRow; vm: NotesPageVM }): JSX.Element {
  return (
    <div class="flex min-w-0 flex-col gap-2">
      <NoteLines note={props.note} region="item" />
      <NoteText note={props.note} region="item" />
      <NoteControls note={props.note} region="item" vm={props.vm} />
    </div>
  );
}

/** The right sidebar ("Contents"): the focused note in full. */
function Contents(props: { vm: NotesPageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <section
      class="flex h-full min-h-0 flex-col overflow-y-auto"
      aria-label={format(t`Contents`)}
      data-testid="notes-contents"
    >
      <Show
        when={vm.focused()}
        fallback={
          <Show when={vm.state() === 'ready' && vm.notes().length > 0}>
            <p class="px-4 py-3 text-xs text-secondary">
              {format(
                t({
                  comment: 'j and k are keyboard keys and stay as they are',
                })`Select a note, or move with j and k.`,
              )}
            </p>
          </Show>
        }
      >
        {note => (
          <article
            class="flex flex-col gap-3 px-4 py-3"
            data-testid="notes-contents-note"
            data-note-id={note().id}
          >
            <h2 class="text-base font-semibold leading-snug text-heading">
              {format(t({ ctx: 'noun' })`Note`)}
            </h2>
            <NoteLines note={note()} region="contents" />
            <NoteText note={note()} region="contents" />
            <NoteControls note={note()} region="contents" vm={vm} />
          </article>
        )}
      </Show>
    </section>
  );
}

export function NotesPageView(props: { vm: NotesPageVM }): JSX.Element {
  const vm = props.vm;
  const rowByKey = createMemo(() => new Map(vm.notes().map(n => [n.id, n] as const)));
  const listed = () => vm.state() === 'ready' && vm.notes().length > 0;

  const center = (
    <section
      class="flex min-h-0 min-w-0 flex-1 flex-col"
      aria-label={format(t`Notes`)}
      data-testid="notes-page-center"
      data-state={vm.state()}
    >
      {/* One toolbar row: which notes, and Record a note. */}
      <div class="flex min-h-12 flex-none flex-wrap items-center gap-2 border-b border-bdr-subtle px-inset-panel py-2">
        <div class="flex flex-1 flex-wrap gap-1" role="group" aria-label={format(t`Which notes`)}>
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
                {format(STATUS_LABEL[status])}
              </button>
            )}
          </For>
        </div>
        <A
          href="/notes/new?from=/notes"
          class={`${control} btn-primary`}
          data-testid="notes-record"
        >
          {format(t`Record a note`)}
        </A>
      </div>

      <div class="min-h-0 flex-1 scroll-py-inset-panel overflow-y-auto p-inset-panel">
        <Switch>
          <Match when={vm.state() === 'loading'}>
            <CardListSkeleton testId="notes-loading" />
          </Match>
          <Match when={vm.state() === 'error'}>
            <div
              class="mx-auto flex max-w-md flex-col items-center gap-2 py-16 text-center"
              role="alert"
              data-testid="notes-error"
            >
              <p class="text-[13px] text-status-error">
                {(() => {
                  const detail = vm.loadError() ?? '';
                  return format(
                    t({
                      comment: 'detail is the error that stopped the read',
                    })`Could not read the notes: ${detail}`,
                  );
                })()}
              </p>
              <button
                type="button"
                class={`${control} border border-default text-primary`}
                onClick={() => vm.reload()}
                data-testid="notes-retry"
              >
                {format(t`Retry`)}
              </button>
            </div>
          </Match>
          <Match when={vm.notes().length === 0}>
            <p
              class="mx-auto py-16 text-center text-[13px] text-secondary"
              role="status"
              data-testid="notes-empty"
            >
              {vm.emptyText()}
            </p>
          </Match>
        </Switch>
        <CardList
          keys={vm.keys()}
          selected={vm.selected()}
          idPrefix="notes"
          label={format(t`Notes`)}
          testId="notes-list"
          cardTestId="notes-item"
          hidden={!listed()}
          loading={vm.state() === 'loading'}
          onSelect={id => vm.open(id)}
          onKey={vm.onKey}
          card={id => (
            <Show when={rowByKey().get(id)}>{note => <NoteCard note={note()} vm={vm} />}</Show>
          )}
          cardAttributes={id => ({ 'data-note-id': id })}
        />
      </div>
    </section>
  );

  return (
    <BrowsePageFrame
      shell={vm}
      title={format(t`Notes`)}
      testId="notes"
      rightToggleLabel={format(t`Toggle the note's contents sidebar`)}
      center={center}
      contents={<Contents vm={vm} />}
    />
  );
}

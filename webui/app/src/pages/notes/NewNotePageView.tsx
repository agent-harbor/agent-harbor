/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The View of `/notes/new` (specs/Phone-PWA.md § Voice Notes on the Phone):
 * one large button, one tap to record and one to stop, the elapsed time and a
 * level meter while recording, then "Noted". Nothing is read back. Drawn from
 * its ViewModel (`new-note-page-vm.ts`).
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { NewNotePageVM } from './new-note-page-vm';

export function NewNotePageView(props: { vm: NewNotePageVM }): JSX.Element {
  const vm = props.vm;
  return (
    <main
      class="flex h-full flex-col items-center justify-center gap-6 p-6 text-center"
      data-testid="new-note-page"
      data-state={vm.state()}
    >
      <h1 class="text-lg font-semibold">{format(t`Voice note`)}</h1>
      <button
        type="button"
        class="flex h-40 w-40 items-center justify-center rounded-full text-xl font-semibold shadow-lg"
        classList={{ 'bg-red-600 text-white': vm.recording(), 'btn-primary': !vm.recording() }}
        data-testid="new-note-record"
        aria-pressed={vm.recording()}
        disabled={vm.state() === 'saving'}
        onClick={() => vm.toggle()}
      >
        {vm.recording()
          ? format(t({ ctx: 'stop recording' })`Stop`)
          : format(t({ ctx: 'verb' })`Record`)}
      </button>
      <Show when={vm.recording()}>
        <div class="flex flex-col items-center gap-2">
          <span class="font-mono text-2xl" data-testid="new-note-elapsed">
            {vm.elapsed()}
          </span>
          <div
            class="h-2 w-48 overflow-hidden rounded bg-surface-inset"
            role="meter"
            aria-label={format(t`Microphone level`)}
            aria-valuemin={0}
            aria-valuemax={1}
            aria-valuenow={vm.level()}
            data-testid="new-note-level"
          >
            {/* RMS of speech is small; scaled so normal speech fills most of the bar. */}
            <div
              class="h-full bg-green-500"
              style={{ width: `${Math.min(100, Math.round(vm.level() * 400))}%` }}
            />
          </div>
        </div>
      </Show>
      <Show when={vm.state() === 'noted'}>
        <p class="text-2xl font-semibold" role="status" data-testid="new-note-noted">
          {format(t({ comment: 'Shown once a voice note is safely queued' })`Noted`)}
        </p>
      </Show>
      <Show when={vm.saveError()}>
        {reason => (
          <p class="text-sm text-red-600" role="alert" data-testid="new-note-unsaved">
            {(() => {
              const detail = reason();
              return format(
                t({
                  comment: 'detail is the storage error the browser reported',
                })`The note was not saved on this phone (${detail}). It is kept while this page stays open and uploads when the network returns.`,
              );
            })()}
          </p>
        )}
      </Show>
      <Show when={vm.waitingWarning()}>
        {warning => (
          <p class="text-sm text-secondary" data-testid="new-note-waiting">
            {warning()}
          </p>
        )}
      </Show>
      <Show when={vm.error()}>
        {message => (
          <p class="text-sm text-red-600" role="alert" data-testid="new-note-error">
            {(() => {
              const detail = message();
              return format(
                t({
                  comment: 'detail is the error the browser reported',
                })`The microphone could not be opened: ${detail}`,
              );
            })()}
          </p>
        )}
      </Show>
    </main>
  );
}

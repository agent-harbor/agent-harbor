/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The rough-note capture page, `/notes/new` (specs/Phone-PWA.md § Voice Notes
 * on the Phone): one large button, one tap to record and one to stop, the
 * elapsed time and a level meter while recording, then "Noted". Nothing is
 * read back. The recording, queueing and upload are `lib/notes/note-capture.ts`;
 * this component draws them.
 */

import { createSignal, onCleanup, Show, type JSX } from 'solid-js';

import { createNoteCapture, type NoteCapture } from '../../lib/notes/note-capture';
import { createIndexedDbNoteStore, uploadPendingNotes } from '../../lib/notes/note-queue';
import { startBrowserVoiceCapture } from '../../lib/voice/audio-capture';

/** `m:ss` for a duration in milliseconds. */
export function formatElapsed(ms: number): string {
  const seconds = Math.floor(ms / 1000);
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

export interface NewNotePageProps {
  /** Where the page was opened from (`?source=shortcut` → `phone-shortcut`). */
  surface: string;
  /** The capture to draw; the browser's by default (stories pass a stand-in). */
  capture?: NoteCapture;
}

function browserCapture(surface: string): NoteCapture {
  const store = createIndexedDbNoteStore();
  return createNoteCapture({
    startCapture: options => startBrowserVoiceCapture(options),
    store,
    upload: () => uploadPendingNotes(store),
    now: () => Date.now(),
    newId: () => crypto.randomUUID(),
    vibrate: ms => {
      // Not every browser has it (iOS Safari does not).
      if (typeof navigator.vibrate === 'function') navigator.vibrate(ms);
    },
    surface,
  });
}

export function NewNotePage(props: NewNotePageProps): JSX.Element {
  const capture = props.capture ?? browserCapture(props.surface);
  // The elapsed time is read from the clock; a tick redraws it while recording.
  const [tick, setTick] = createSignal(0);
  const timer = setInterval(() => setTick(t => t + 1), 250);
  onCleanup(() => {
    clearInterval(timer);
    // Leaving the page mid-recording keeps what was said.
    void capture.stop();
  });
  const recording = () => capture.state() === 'recording';
  const toggle = () => (recording() ? capture.stop() : capture.start());

  return (
    <main
      class="flex h-full flex-col items-center justify-center gap-6 p-6 text-center"
      data-testid="new-note-page"
      data-state={capture.state()}
    >
      <h1 class="text-lg font-semibold">Voice note</h1>
      <button
        type="button"
        class="flex h-40 w-40 items-center justify-center rounded-full text-xl font-semibold shadow-lg"
        classList={{
          'bg-red-600 text-white': recording(),
          'btn-primary': !recording(),
        }}
        data-testid="new-note-record"
        aria-pressed={recording()}
        disabled={capture.state() === 'saving'}
        onClick={() => void toggle()}
      >
        {recording() ? 'Stop' : 'Record'}
      </button>
      <Show when={recording()}>
        <div class="flex flex-col items-center gap-2">
          <span class="font-mono text-2xl" data-testid="new-note-elapsed">
            {(tick(), formatElapsed(capture.elapsedMs()))}
          </span>
          <div
            class="h-2 w-48 overflow-hidden rounded bg-surface-inset"
            role="meter"
            aria-label="Microphone level"
            aria-valuemin={0}
            aria-valuemax={1}
            aria-valuenow={capture.level()}
            data-testid="new-note-level"
          >
            {/* RMS of speech is small; scaled so normal speech fills most of the bar. */}
            <div
              class="h-full bg-green-500"
              style={{ width: `${Math.min(100, Math.round(capture.level() * 400))}%` }}
            />
          </div>
        </div>
      </Show>
      <Show when={capture.state() === 'noted'}>
        <p class="text-2xl font-semibold" role="status" data-testid="new-note-noted">
          Noted
        </p>
      </Show>
      <Show when={capture.error()}>
        {message => (
          <p class="text-sm text-red-600" role="alert" data-testid="new-note-error">
            The microphone could not be opened: {message()}
          </p>
        )}
      </Show>
    </main>
  );
}

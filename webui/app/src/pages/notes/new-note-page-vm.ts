/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ViewModel of `/notes/new`, the rough-note capture page
 * (specs/Phone-PWA.md § Voice Notes on the Phone; WTA-AREQ3). It composes
 * the note capture (`lib/notes/note-capture.ts`: record, queue, upload) over
 * the page's services, and adds what the page shows: the elapsed time, which
 * it refreshes on a timer the services provide, and the surface the page was
 * opened from.
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

import {
  createNoteCapture,
  type NoteCaptureDeps,
  type NoteCaptureState,
} from '../../lib/notes/note-capture';

/** What the page needs from the world; `services-context.tsx` has the live ones. */
export interface NewNotePageServices extends Omit<NoteCaptureDeps, 'surface'> {
  /** Call `fn` every `ms` milliseconds until the returned function is called. */
  every(ms: number, fn: () => void): () => void;
}

export interface NewNotePageParams {
  /** The `source` query parameter: `shortcut` when opened from the manifest shortcut. */
  source?: string | undefined;
}

export interface NewNotePageVM {
  state: Accessor<NoteCaptureState>;
  recording: Accessor<boolean>;
  /** `m:ss` recorded so far, refreshed while recording. */
  elapsed: Accessor<string>;
  /** The latest level, 0–1. */
  level: Accessor<number>;
  error: Accessor<string | null>;
  /** Why the last note was not saved on the phone, when it was not. */
  saveError: Accessor<string | null>;
  /** The eviction warning, while notes wait and storage is not persistent. */
  waitingWarning: Accessor<string | null>;
  /** One tap: start, or stop when recording. */
  toggle(): void;
}

/** `m:ss` for a duration in milliseconds. */
export function formatElapsed(ms: number): string {
  const seconds = Math.floor(ms / 1000);
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
}

/**
 * What the page says while notes wait on a phone whose storage is not
 * persistent (Phone-PWA.md § Voice Notes on the Phone), or null.
 */
export function waitingWarning(waiting: number, persisted: boolean): string | null {
  if (persisted || waiting === 0) return null;
  const notes = waiting === 1 ? '1 note is' : `${waiting} notes are`;
  return `${notes} waiting to upload. They may be lost if the phone runs low on storage.`;
}

/** The note's surface for the page's `source` (Communication-Channels § Rough Notes). */
export function noteSurface(source: string | undefined): string {
  return source === 'shortcut' ? 'phone-shortcut' : 'phone-app';
}

export function createNewNotePageVM(
  services: NewNotePageServices,
  params: NewNotePageParams,
): NewNotePageVM {
  const capture = createNoteCapture({ ...services, surface: noteSurface(params.source) });
  // The elapsed time is read from the clock; a tick redraws it while recording.
  const [tick, setTick] = createSignal(0);
  const stopTimer = services.every(250, () => setTick(t => t + 1));
  onCleanup(() => {
    stopTimer();
    // Leaving the page mid-recording keeps what was said.
    void capture.stop().finally(() => capture.dispose());
  });
  const recording = () => capture.state() === 'recording';
  return {
    state: capture.state,
    recording,
    elapsed: () => (tick(), formatElapsed(capture.elapsedMs())),
    level: capture.level,
    error: capture.error,
    saveError: capture.saveError,
    waitingWarning: () => waitingWarning(capture.waiting(), capture.persisted()),
    toggle: () => void (recording() ? capture.stop() : capture.start()),
  };
}

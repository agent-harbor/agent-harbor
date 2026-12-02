/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The rough-note capture behind `/notes/new` (specs/Phone-PWA.md § Voice Notes
 * on the Phone; specs/Communication-Channels.md § Rough Notes).
 *
 * One tap starts, one tap stops. The microphone opens only on start and closes
 * on stop. While recording, the page shows the elapsed time and a level. On
 * stop, the page asks for persistent storage, puts the note in the phone's
 * queue (IndexedDB) **before** anything is sent, and only once that write has
 * committed shows "Noted" with a short vibration and uploads the queue; an
 * upload that fails leaves the note queued for the next pass (`note-queue.ts`).
 * Nothing is read back.
 *
 * Durability (Phone-PWA.md § Voice Notes on the Phone): a note whose queue
 * write fails (a full quota, a storage error) is not "Noted". The page says it
 * was not saved and keeps the note in memory, uploading it at once and again
 * whenever the network returns, until the page is closed; once uploaded it is
 * "Noted". The page also shows how many notes are waiting and whether the
 * browser keeps them persistently, since otherwise it may evict them.
 *
 * The audio is kept as 16 kHz mono 16-bit WAV, the rate the hub's speech
 * recognition takes: a 300 s note (`[voice.notes] max_duration_secs`) is then
 * about 9.6 MB, under the hub's 16 MiB upload limit, where the browser's own
 * 48 kHz would not be. A note stops by itself at that length.
 */

import { createSignal, type Accessor } from 'solid-js';

import { encodeMonoPcm16Wav, type VoiceCaptureStartOptions } from '../voice/audio-capture';
import type { NoteStore, PendingNote } from './note-queue';

/** The rate notes are stored and uploaded at. */
export const NOTE_SAMPLE_RATE = 16_000;

/** The longest note, in seconds (`[voice.notes] max_duration_secs`). */
export const MAX_NOTE_SECONDS = 300;

/** The vibration on "Noted", in ms (where the platform has the Vibration API). */
const NOTED_VIBRATION_MS = 80;

/**
 * Downsample mono PCM from `fromRate` to `toRate` by averaging the input
 * samples that fall in each output sample's span (a box filter), which keeps
 * the speech band and avoids the aliasing plain decimation would add.
 */
export function downsample(samples: Float32Array, fromRate: number, toRate: number): Float32Array {
  if (fromRate === toRate) return samples;
  if (fromRate < toRate) throw new RangeError(`cannot upsample ${fromRate} Hz to ${toRate} Hz`);
  const ratio = fromRate / toRate;
  const out = new Float32Array(Math.floor(samples.length / ratio));
  for (let i = 0; i < out.length; i += 1) {
    const start = Math.floor(i * ratio);
    const end = Math.min(samples.length, Math.floor((i + 1) * ratio));
    let sum = 0;
    for (let j = start; j < end; j += 1) sum += samples[j] ?? 0;
    out[i] = end > start ? sum / (end - start) : 0;
  }
  return out;
}

/** The RMS level of one block of samples (0 for an empty block). */
export function levelOf(samples: Float32Array): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (const v of samples) sum += v * v;
  return Math.sqrt(sum / samples.length);
}

/** Opens the microphone (`startBrowserVoiceCapture` in the app). */
export type CaptureStarter = (
  options: Pick<VoiceCaptureStartOptions, 'onSamples'>,
) => Promise<{ stop: () => Promise<unknown> }>;

/** `unsaved`: the queue write failed; the note is held in memory until uploaded. */
export type NoteCaptureState = 'idle' | 'recording' | 'saving' | 'noted' | 'unsaved';

export interface NoteCaptureDeps {
  startCapture: CaptureStarter;
  /** The phone's queue; a note is put here before any upload. */
  store: NoteStore;
  /** Upload the queue (`uploadPendingNotes`); its failure keeps the note queued. */
  upload: () => Promise<unknown>;
  /** Upload the notes of another store (the in-memory one of unsaved notes). */
  uploadFrom: (store: NoteStore) => Promise<unknown>;
  /**
   * Ask the browser to keep the origin's storage persistent
   * (`navigator.storage.persist()`); resolves whether it is.
   */
  ensurePersistence?: () => Promise<boolean>;
  /** Call `fn` whenever the network returns; returns the unsubscribe. */
  whenOnline?: (fn: () => void) => () => void;
  /** Milliseconds since the epoch (`Date.now`). */
  now: () => number;
  /** A new note id (`crypto.randomUUID`). */
  newId: () => string;
  /** `navigator.vibrate`, where it exists. */
  vibrate?: (ms: number) => void;
  /** Where the note was captured (`phone-shortcut`, `phone-app`). */
  surface: string;
  /** The page in focus, a same-origin path, when there is one. */
  context?: string | undefined;
}

export interface NoteCapture {
  state: Accessor<NoteCaptureState>;
  /** The level of the latest block, 0–1. */
  level: Accessor<number>;
  /** Why the microphone could not open, when it could not. */
  error: Accessor<string | null>;
  /** Why the last note was not saved to the queue, when it was not. */
  saveError: Accessor<string | null>;
  /** Notes waiting in the queue (refreshed after each note and upload). */
  waiting: Accessor<number>;
  /** Whether the browser keeps the queue persistently (not evicted under pressure). */
  persisted: Accessor<boolean>;
  /** Time recorded so far (not reactive; the page refreshes it on a timer). */
  elapsedMs(): number;
  start(): Promise<void>;
  stop(): Promise<void>;
  /** Stop listening for the network (the page is closing). */
  dispose(): void;
}

/** An in-memory note store: the unsaved notes, which last as long as the page. */
function memoryNoteStore(): NoteStore {
  const notes = new Map<string, PendingNote>();
  return {
    put: async note => void notes.set(note.id, note),
    list: async () => [...notes.values()],
    remove: async id => void notes.delete(id),
  };
}

export function createNoteCapture(deps: NoteCaptureDeps): NoteCapture {
  const [state, setState] = createSignal<NoteCaptureState>('idle');
  const [level, setLevel] = createSignal(0);
  const [error, setError] = createSignal<string | null>(null);
  const [saveError, setSaveError] = createSignal<string | null>(null);
  const [waiting, setWaiting] = createSignal(0);
  const [persisted, setPersisted] = createSignal(true);
  const unsaved = memoryNoteStore();
  let stopListening: (() => void) | undefined;
  let blocks: Float32Array[] = [];
  let rate = NOTE_SAMPLE_RATE;
  let startedAt = 0;
  let controller: { stop: () => Promise<unknown> } | null = null;
  let stopping: Promise<void> | null = null;

  const elapsedMs = () => (state() === 'recording' ? deps.now() - startedAt : 0);

  async function finish(): Promise<void> {
    const open = controller;
    controller = null;
    setState('saving');
    setLevel(0);
    await open?.stop().catch(() => undefined);
    const total = blocks.reduce((n, b) => n + b.length, 0);
    if (total === 0) {
      blocks = [];
      setState('idle');
      return;
    }
    const joined = new Float32Array(total);
    let offset = 0;
    for (const block of blocks) {
      joined.set(block, offset);
      offset += block.length;
    }
    blocks = [];
    const wav = encodeMonoPcm16Wav(downsample(joined, rate, NOTE_SAMPLE_RATE), NOTE_SAMPLE_RATE);
    const note: PendingNote = {
      id: deps.newId(),
      capturedAt: new Date(startedAt).toISOString(),
      surface: deps.surface,
      ...(deps.context ? { context: deps.context } : {}),
      wav,
      attempts: 0,
    };
    setSaveError(null);
    setPersisted(await (deps.ensurePersistence?.() ?? Promise.resolve(true)).catch(() => false));
    try {
      // Resolves once the write has committed (`note-queue.ts`).
      await deps.store.put(note);
    } catch (cause) {
      await unsaved.put(note);
      setState('unsaved');
      setSaveError(cause instanceof Error ? `${cause.name}: ${cause.message}` : String(cause));
      stopListening ??= deps.whenOnline?.(() => void uploadUnsaved());
      await uploadUnsaved();
      return;
    }
    noted();
    // The note is safe in the queue; a failed upload is retried later.
    await deps.upload().catch(() => undefined);
    await refreshWaiting();
  }

  function noted() {
    setState('noted');
    deps.vibrate?.(NOTED_VIBRATION_MS);
  }

  async function refreshWaiting() {
    setWaiting((await deps.store.list().catch(() => [])).length);
  }

  /** Upload the notes held in memory; once none is left, the last one is Noted. */
  async function uploadUnsaved() {
    await deps.uploadFrom(unsaved).catch(() => undefined);
    if ((await unsaved.list()).length === 0 && state() === 'unsaved') {
      setSaveError(null);
      noted();
    }
  }

  return {
    state,
    level,
    error,
    saveError,
    waiting,
    persisted,
    elapsedMs,
    async start() {
      if (state() === 'recording' || state() === 'saving') return;
      setError(null);
      setSaveError(null);
      blocks = [];
      startedAt = deps.now();
      setState('recording');
      try {
        controller = await deps.startCapture({
          onSamples: (samples, sampleRate) => {
            if (state() !== 'recording') return;
            rate = sampleRate;
            // The capture reuses its buffer, so each block is copied.
            blocks.push(Float32Array.from(samples));
            setLevel(levelOf(samples));
            if (deps.now() - startedAt >= MAX_NOTE_SECONDS * 1_000) void this.stop();
          },
        });
      } catch (cause) {
        controller = null;
        setState('idle');
        setError(cause instanceof Error ? cause.message : String(cause));
      }
    },
    stop() {
      if (state() !== 'recording') return stopping ?? Promise.resolve();
      stopping = finish().finally(() => {
        stopping = null;
      });
      return stopping;
    },
    dispose() {
      stopListening?.();
      stopListening = undefined;
    },
  };
}

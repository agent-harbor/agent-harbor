/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the rough-note capture (specs/Phone-PWA.md § Voice Notes on
 * the Phone).
 *
 * Mock justification: the microphone is a hand-written capture double that
 * replays fixed sample blocks, and the note store is an in-memory map; jsdom
 * has neither a microphone nor IndexedDB. The real path (Chromium's fake
 * capture from a WAV, IndexedDB, a real hub) is phn_m4_note_capture_e2e.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  MAX_NOTE_SECONDS,
  NOTE_SAMPLE_RATE,
  createNoteCapture,
  downsample,
  levelOf,
  type CaptureStarter,
} from '../note-capture';
import type { NoteStore, PendingNote } from '../note-queue';

describe('downsample', () => {
  it('averages 48 kHz down to 16 kHz', () => {
    const input = Float32Array.from([0.3, 0.3, 0.3, -0.6, -0.6, -0.6]);
    expect(Array.from(downsample(input, 48_000, 16_000))).toEqual([
      expect.closeTo(0.3, 5),
      expect.closeTo(-0.6, 5),
    ]);
  });

  it('leaves 16 kHz alone and refuses to upsample', () => {
    const input = Float32Array.from([0.1, 0.2]);
    expect(downsample(input, 16_000, 16_000)).toBe(input);
    expect(() => downsample(input, 8_000, 16_000)).toThrow(RangeError);
  });

  it('handles a rate that is not a multiple (44.1 kHz)', () => {
    const input = new Float32Array(44_100).fill(0.5);
    const out = downsample(input, 44_100, 16_000);
    expect(out.length).toBe(16_000);
    expect(out.every(v => Math.abs(v - 0.5) < 1e-6)).toBe(true);
  });
});

describe('levelOf', () => {
  it('is the RMS of a block, 0 for silence or an empty block', () => {
    expect(levelOf(Float32Array.from([0.5, -0.5]))).toBeCloseTo(0.5);
    expect(levelOf(new Float32Array(4))).toBe(0);
    expect(levelOf(new Float32Array(0))).toBe(0);
  });
});

function memoryStore(): NoteStore & { notes: Map<string, PendingNote> } {
  const notes = new Map<string, PendingNote>();
  return {
    notes,
    put: async note => void notes.set(note.id, note),
    list: async () => [...notes.values()],
    remove: async id => void notes.delete(id),
  };
}

/** A microphone double: `feed` pushes a block; stop reports it stopped. */
function microphone(rate = 48_000) {
  let onSamples: ((samples: Float32Array, rate: number) => void) | undefined;
  const stopped = vi.fn(async () => null);
  const start: CaptureStarter = async options => {
    onSamples = options.onSamples;
    return { stop: stopped };
  };
  return {
    start: vi.fn(start),
    feed: (samples: Float32Array) => onSamples?.(samples, rate),
    stopped,
  };
}

function harness(
  overrides: {
    upload?: () => Promise<unknown>;
    store?: NoteStore & { notes: Map<string, PendingNote> };
    persisted?: boolean;
    uploadFrom?: (store: NoteStore) => Promise<unknown>;
  } = {},
) {
  const store = overrides.store ?? memoryStore();
  const mic = microphone();
  let clock = Date.parse('2026-11-29T10:00:00Z');
  const vibrate = vi.fn();
  const upload = vi.fn(overrides.upload ?? (async () => ({})));
  const calls: string[] = [];
  const ensurePersistence = vi.fn(async () => {
    calls.push('persist');
    return overrides.persisted ?? true;
  });
  const uploadFrom = vi.fn(overrides.uploadFrom ?? (async () => ({})));
  let onlineListener: (() => void) | undefined;
  const capture = createNoteCapture({
    startCapture: mic.start,
    store: {
      ...store,
      put: async note => {
        calls.push('put');
        await store.put(note);
      },
    },
    upload,
    uploadFrom,
    now: () => clock,
    newId: () => '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f',
    vibrate,
    ensurePersistence,
    whenOnline: fn => {
      onlineListener = fn;
      return () => (onlineListener = undefined);
    },
    surface: 'phone-shortcut',
  });
  return {
    capture,
    store,
    mic,
    vibrate,
    upload,
    uploadFrom,
    calls,
    goOnline: () => onlineListener?.(),
    advance: (ms: number) => (clock += ms),
  };
}

/** A queue whose writes fail, as a full quota does. */
function failingStore(): NoteStore & { notes: Map<string, PendingNote> } {
  const store = memoryStore();
  return {
    ...store,
    put: async () => {
      throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
    },
  };
}

describe('createNoteCapture', () => {
  it('opens the microphone only on start, and records until stop', async () => {
    const h = harness();
    expect(h.mic.start).not.toHaveBeenCalled();
    expect(h.capture.state()).toBe('idle');
    await h.capture.start();
    expect(h.mic.start).toHaveBeenCalledOnce();
    expect(h.capture.state()).toBe('recording');
    h.mic.feed(new Float32Array(48_000).fill(0.25));
    h.advance(1_000);
    expect(h.capture.elapsedMs()).toBe(1_000);
    expect(h.capture.level()).toBeCloseTo(0.25);
    await h.capture.stop();
    expect(h.mic.stopped).toHaveBeenCalledOnce();
  });

  it('keeps the note before uploading it, says Noted and vibrates', async () => {
    const h = harness();
    await h.capture.start();
    h.mic.feed(new Float32Array(48_000).fill(0.1));
    await h.capture.stop();
    const kept = [...h.store.notes.values()];
    expect(kept).toHaveLength(1);
    expect(kept[0]).toMatchObject({
      id: '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f',
      capturedAt: '2026-11-29T10:00:00.000Z',
      surface: 'phone-shortcut',
      attempts: 0,
    });
    // 1 s at 16 kHz, 16-bit mono, plus the 44-byte header.
    expect(kept[0]!.wav.length).toBe(44 + NOTE_SAMPLE_RATE * 2);
    expect(new TextDecoder().decode(kept[0]!.wav.slice(0, 4))).toBe('RIFF');
    expect(h.capture.state()).toBe('noted');
    expect(h.vibrate).toHaveBeenCalledWith(80);
    expect(h.upload).toHaveBeenCalledOnce();
  });

  it('a failed upload does not lose the note or the Noted', async () => {
    const h = harness({
      upload: async () => {
        throw new Error('offline');
      },
    });
    await h.capture.start();
    h.mic.feed(new Float32Array(4_800).fill(0.1));
    await h.capture.stop();
    expect(h.capture.state()).toBe('noted');
    expect(h.store.notes.size).toBe(1);
  });

  it('keeps nothing when nothing was recorded', async () => {
    const h = harness();
    await h.capture.start();
    await h.capture.stop();
    expect(h.store.notes.size).toBe(0);
    expect(h.capture.state()).toBe('idle');
    expect(h.upload).not.toHaveBeenCalled();
  });

  it('stops by itself at the longest note', async () => {
    const h = harness();
    await h.capture.start();
    h.mic.feed(new Float32Array(48_000).fill(0.1));
    h.advance(MAX_NOTE_SECONDS * 1_000);
    h.mic.feed(new Float32Array(480).fill(0.1));
    await vi.waitFor(() => expect(h.capture.state()).toBe('noted'));
    expect(h.store.notes.size).toBe(1);
  });

  it('reports a microphone that cannot open, and returns to idle', async () => {
    const h = harness();
    h.mic.start.mockRejectedValueOnce(new Error('NotAllowedError'));
    await h.capture.start();
    expect(h.capture.state()).toBe('idle');
    expect(h.capture.error()).toContain('NotAllowedError');
  });

  it('a second note after Noted gets its own recording', async () => {
    const h = harness();
    await h.capture.start();
    h.mic.feed(new Float32Array(4_800).fill(0.1));
    await h.capture.stop();
    await h.capture.start();
    expect(h.capture.state()).toBe('recording');
    expect(h.capture.elapsedMs()).toBe(0);
  });
});

describe('queue durability (Phone-PWA.md § Voice Notes on the Phone)', () => {
  async function recordOne(h: ReturnType<typeof harness>) {
    await h.capture.start();
    h.mic.feed(new Float32Array(4_800).fill(0.1));
    await h.capture.stop();
  }

  it('asks for persistent storage before it queues the note', async () => {
    const h = harness();
    await recordOne(h);
    expect(h.calls).toEqual(['persist', 'put']);
  });

  it('counts the notes waiting, and says whether storage is persistent', async () => {
    const h = harness({ persisted: false });
    await recordOne(h);
    expect(h.capture.state()).toBe('noted');
    expect(h.capture.waiting()).toBe(1);
    expect(h.capture.persisted()).toBe(false);
  });

  it('a failed queue write is not Noted: it says so and keeps the note in memory', async () => {
    const h = harness({
      store: failingStore(),
      uploadFrom: async () => {
        throw new Error('offline');
      },
    });
    await recordOne(h);
    expect(h.capture.state()).toBe('unsaved');
    expect(h.capture.saveError()).toContain('QuotaExceededError');
    expect(h.vibrate).not.toHaveBeenCalled();
    // It tried at once, and will again when the network returns.
    expect(h.uploadFrom).toHaveBeenCalledOnce();
  });

  it('uploads the unsaved note when the network returns, and then it is Noted', async () => {
    const memory: PendingNote[] = [];
    let online = false;
    const h = harness({
      store: failingStore(),
      uploadFrom: async store => {
        if (!online) throw new Error('offline');
        for (const note of await store.list()) {
          memory.push(note);
          await store.remove(note.id);
        }
      },
    });
    await recordOne(h);
    expect(h.capture.state()).toBe('unsaved');
    online = true;
    h.goOnline();
    await vi.waitFor(() => expect(h.capture.state()).toBe('noted'));
    expect(memory).toHaveLength(1);
    expect(h.vibrate).toHaveBeenCalled();
  });
});

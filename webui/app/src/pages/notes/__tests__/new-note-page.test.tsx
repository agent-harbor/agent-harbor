/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The rough-note capture page, `/notes/new` (specs/Phone-PWA.md § Voice Notes
 * on the Phone), as the page View over its ViewModel (WTA-AREQ3, WTA-AREQ4).
 *
 * Mock justification: the page's services are in-memory doubles (a
 * microphone that replays a block of samples, a map for the note queue, a
 * manual clock and timer), because jsdom has no microphone, IndexedDB or real
 * time. The real path (Chromium's fake microphone, IndexedDB, a hub) is
 * phn_m4_note_capture_e2e.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';

import type { PendingNote } from '../../../lib/notes/note-queue';
import { NewNotePageView } from '../NewNotePageView';
import { createNewNotePageVM, pageInFocus, type NewNotePageServices } from '../new-note-page-vm';

afterEach(cleanup);

function services(overrides: Partial<NewNotePageServices> = {}) {
  const notes = new Map<string, PendingNote>();
  let onSamples: ((samples: Float32Array, rate: number) => void) | undefined;
  let tick: (() => void) | undefined;
  let clock = Date.parse('2026-11-30T10:00:00Z');
  const value: NewNotePageServices = {
    startCapture: async options => {
      onSamples = options.onSamples;
      return { stop: async () => null };
    },
    store: {
      put: async note => void notes.set(note.id, note),
      list: async () => [...notes.values()],
      remove: async id => void notes.delete(id),
    },
    upload: vi.fn(async () => undefined),
    uploadFrom: vi.fn(async () => undefined),
    ensurePersistence: async () => true,
    whenOnline: () => () => undefined,
    now: () => clock,
    newId: () => '0f8c2a4e-1111-4c3b-9d0e-2a1b3c4d5e6f',
    vibrate: vi.fn(),
    every: (_ms, fn) => {
      tick = fn;
      return () => (tick = undefined);
    },
    ...overrides,
  };
  return {
    value,
    notes,
    feed: (samples: Float32Array) => onSamples?.(samples, 48_000),
    advance: (ms: number) => {
      clock += ms;
      tick?.();
    },
  };
}

function renderPage(source?: string, overrides: Partial<NewNotePageServices> = {}, from?: string) {
  const s = services(overrides);
  render(() => <NewNotePageView vm={createNewNotePageVM(s.value, { source, from })} />);
  return s;
}

describe('/notes/new', () => {
  it('records on one tap and stops on another, showing the time and the level', async () => {
    const s = renderPage('shortcut');
    const button = screen.getByTestId('new-note-record');
    expect(button.textContent).toBe('Record');
    fireEvent.click(button);
    await vi.waitFor(() => expect(button.textContent).toBe('Stop'));
    s.feed(new Float32Array(48_000).fill(0.2));
    s.advance(65_000);
    expect(screen.getByTestId('new-note-elapsed').textContent).toBe('1:05');
    expect(Number(screen.getByTestId('new-note-level').getAttribute('aria-valuenow'))).toBeCloseTo(
      0.2,
    );
    fireEvent.click(button);
    expect(await screen.findByTestId('new-note-noted')).toHaveProperty('textContent', 'Noted');
  });

  it('keeps the note with the surface it was opened from', async () => {
    const s = renderPage('shortcut');
    fireEvent.click(screen.getByTestId('new-note-record'));
    await vi.waitFor(() => expect(screen.getByTestId('new-note-record').textContent).toBe('Stop'));
    s.feed(new Float32Array(4_800).fill(0.1));
    fireEvent.click(screen.getByTestId('new-note-record'));
    await screen.findByTestId('new-note-noted');
    expect([...s.notes.values()][0]?.surface).toBe('phone-shortcut');
    expect(s.value.upload).toHaveBeenCalledOnce();
    expect(s.value.vibrate).toHaveBeenCalled();
  });

  it('is the app surface when not opened from the shortcut', async () => {
    const s = renderPage(undefined);
    fireEvent.click(screen.getByTestId('new-note-record'));
    await vi.waitFor(() => expect(screen.getByTestId('new-note-record').textContent).toBe('Stop'));
    s.feed(new Float32Array(4_800).fill(0.1));
    fireEvent.click(screen.getByTestId('new-note-record'));
    await screen.findByTestId('new-note-noted');
    expect([...s.notes.values()][0]?.surface).toBe('phone-app');
  });

  it('says so when the microphone cannot open', async () => {
    renderPage('shortcut', {
      startCapture: async () => {
        throw new Error('NotAllowedError');
      },
    });
    fireEvent.click(screen.getByTestId('new-note-record'));
    expect((await screen.findByTestId('new-note-error')).textContent).toContain('NotAllowedError');
    expect(screen.getByTestId('new-note-record').textContent).toBe('Record');
  });
});

describe('/notes/new durability', () => {
  it('warns while notes wait and storage is not persistent', async () => {
    const s = renderPage('shortcut', { ensurePersistence: async () => false });
    fireEvent.click(screen.getByTestId('new-note-record'));
    await vi.waitFor(() => expect(screen.getByTestId('new-note-record').textContent).toBe('Stop'));
    s.feed(new Float32Array(4_800).fill(0.1));
    fireEvent.click(screen.getByTestId('new-note-record'));
    expect((await screen.findByTestId('new-note-waiting')).textContent).toContain(
      '1 note is waiting',
    );
  });

  it('says a note was not saved when the queue write fails, and does not say Noted', async () => {
    const s = renderPage('shortcut', {
      store: {
        put: async () => {
          throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
        },
        list: async () => [],
        remove: async () => undefined,
      },
      uploadFrom: async () => {
        throw new Error('offline');
      },
    });
    fireEvent.click(screen.getByTestId('new-note-record'));
    await vi.waitFor(() => expect(screen.getByTestId('new-note-record').textContent).toBe('Stop'));
    s.feed(new Float32Array(4_800).fill(0.1));
    fireEvent.click(screen.getByTestId('new-note-record'));
    expect((await screen.findByTestId('new-note-unsaved')).textContent).toContain(
      'QuotaExceededError',
    );
    expect(screen.queryByTestId('new-note-noted')).toBeNull();
  });
});

describe('the page in focus', () => {
  it('is the same-origin path the page was opened from, and nothing else', () => {
    expect(pageInFocus('/tasks/42')).toBe('/tasks/42');
    expect(pageInFocus('/c/abc?x=1#y')).toBe('/c/abc?x=1#y');
    expect(pageInFocus(undefined)).toBeUndefined();
    expect(pageInFocus('')).toBeUndefined();
    expect(pageInFocus('https://elsewhere.example/x')).toBeUndefined();
    expect(pageInFocus('//elsewhere.example/x')).toBeUndefined();
    // Browsers read a backslash after the first slash as a second slash.
    expect(pageInFocus('/\\elsewhere.example/x')).toBeUndefined();
    expect(pageInFocus('/notes/new')).toBeUndefined();
    expect(pageInFocus('/' + 'a'.repeat(600))).toBeUndefined();
  });

  it('goes with the note', async () => {
    const s = renderPage(undefined, {}, '/tasks/42');
    fireEvent.click(screen.getByTestId('new-note-record'));
    await vi.waitFor(() => expect(screen.getByTestId('new-note-record').textContent).toBe('Stop'));
    s.feed(new Float32Array(4_800).fill(0.1));
    fireEvent.click(screen.getByTestId('new-note-record'));
    await screen.findByTestId('new-note-noted');
    expect([...s.notes.values()][0]?.context).toBe('/tasks/42');
  });
});

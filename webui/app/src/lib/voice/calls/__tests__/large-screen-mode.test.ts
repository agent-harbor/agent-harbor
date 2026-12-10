/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Large-screen mode's setting (WCALL-AREQ8/9): kept per device, followed by
 * this tab's other services at once, declared to the hub on a change, and
 * lasting the tab when storage refuses it. No mocks: a real `Storage` stand-in
 * (an in-memory one, as jsdom's) and a real `EventTarget`.
 */

import { describe, expect, it, vi } from 'vitest';

import { LARGE_SCREEN_KEY, createLargeScreenService, readLargeScreen } from '../large-screen-mode';

function memoryStorage(): Storage {
  const values = new Map<string, string>();
  return {
    get length() {
      return values.size;
    },
    clear: () => values.clear(),
    getItem: key => values.get(key) ?? null,
    key: index => [...values.keys()][index] ?? null,
    removeItem: key => void values.delete(key),
    setItem: (key, value) => void values.set(key, value),
  };
}

describe('large-screen mode (WCALL-AREQ8)', () => {
  it('is off by default, and kept on the device once turned on', async () => {
    const storage = memoryStorage();
    const service = createLargeScreenService({ storage });
    expect(service.enabled()).toBe(false);
    await service.set(true);
    expect(storage.getItem(LARGE_SCREEN_KEY)).toBe('on');
    expect(readLargeScreen(storage)).toBe(true);
    await service.set(false);
    expect(readLargeScreen(storage)).toBe(false);
  });

  it("reaches this tab's other services at once, and declares the surface", async () => {
    const storage = memoryStorage();
    const events = new EventTarget();
    const declare = vi.fn(async (_on: boolean) => undefined);
    const settings = createLargeScreenService({ storage, events, declare });
    const shell = createLargeScreenService({ storage, events });
    await settings.set(true);
    expect(shell.enabled()).toBe(true);
    expect(declare).toHaveBeenCalledWith(true);
  });

  it('lasts the tab when storage refuses it', async () => {
    const refusing = {
      ...memoryStorage(),
      setItem: () => {
        throw new Error('quota');
      },
    } as Storage;
    const service = createLargeScreenService({ storage: refusing });
    await service.set(true);
    expect(service.enabled()).toBe(true);
  });
});

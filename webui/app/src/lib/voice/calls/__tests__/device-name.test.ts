/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "This device's name" (lib/voice/calls/device-name.ts). Mocks: the hub's
 * declaration is a function the test records, since the unit under test is
 * what is kept and what is declared; the route is the hub's own test.
 */

import { describe, expect, it, vi } from 'vitest';

import { DEVICE_NAME_KEY, createDeviceNameService, readDeviceName } from '../device-name';

function storage(): Storage {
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

describe('the device name', () => {
  it('is the default until one is saved, then the saved one, declared to the hub', async () => {
    const kept = storage();
    const declare = vi.fn(async () => undefined);
    const name = createDeviceNameService({
      storage: kept,
      defaultName: 'Firefox on Linux',
      declare,
    });
    expect(name.current()).toBe('Firefox on Linux');
    await name.save('  Kitchen laptop ');
    expect(name.current()).toBe('Kitchen laptop');
    expect(readDeviceName(kept)).toBe('Kitchen laptop');
    expect(declare).toHaveBeenCalledWith('Kitchen laptop');
  });

  it('an empty name goes back to the default', async () => {
    const kept = storage();
    kept.setItem(DEVICE_NAME_KEY, 'Old name');
    const declare = vi.fn(async () => undefined);
    const name = createDeviceNameService({
      storage: kept,
      defaultName: 'Firefox on Linux',
      declare,
    });
    await name.save('   ');
    expect(name.current()).toBe('Firefox on Linux');
    expect(declare).toHaveBeenCalledWith('Firefox on Linux');
  });

  it('a refused storage keeps nothing and still declares', async () => {
    const refusing = {
      getItem: () => {
        throw new Error('denied');
      },
      setItem: () => {
        throw new Error('denied');
      },
      removeItem: () => {
        throw new Error('denied');
      },
    } as unknown as Storage;
    const declare = vi.fn(async () => undefined);
    const name = createDeviceNameService({
      storage: refusing,
      defaultName: 'Safari on macOS',
      declare,
    });
    await name.save('Desk');
    expect(name.current()).toBe('Safari on macOS');
    expect(declare).toHaveBeenCalledWith('Desk');
  });
});

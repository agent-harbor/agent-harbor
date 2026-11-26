/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The theme as an account preference (specs/Design-System/Themes.md THM-8):
 * the sync rules between the device's copy and the account's value, over the
 * stand-in hub.
 */

import { describe, expect, it, vi } from 'vitest';

import type { ThemeSetting } from '@agent-harbor/webui-shared/lib/themes';

import {
  createLiveThemePreferenceService,
  createThemeAccountSync,
  ThemePreferenceUnavailable,
  type ThemeDeviceStore,
  type ThemePreferenceService,
} from '../theme-account-sync';
import {
  createStandInThemePreferenceService,
  type StandInThemePreferenceOptions,
} from '../../stand-ins/theme-preference';

/** The device's copy, in memory. */
function device(saved: ThemeSetting | null = null, pending = false) {
  const store = { saved, pending };
  const api: ThemeDeviceStore = {
    saved: () => store.saved,
    save: setting => {
      store.saved = setting;
    },
    pending: () => store.pending,
    setPending: next => {
      store.pending = next;
    },
  };
  return { store, api };
}

function setup(
  hub: StandInThemePreferenceOptions,
  local: { saved?: ThemeSetting | null; pending?: boolean } = {},
  service?: ThemePreferenceService,
) {
  const account = createStandInThemePreferenceService(hub);
  const dev = device(local.saved ?? null, local.pending ?? false);
  const adopted: ThemeSetting[] = [];
  let clock = 0;
  const sync = createThemeAccountSync({
    service: service ?? account,
    device: dev.api,
    adopt: setting => adopted.push(setting),
    timeoutMs: 50,
    refreshAfterMs: 60_000,
    now: () => clock,
  });
  return {
    account,
    dev: dev.store,
    adopted,
    sync,
    advance: (ms: number) => {
      clock += ms;
    },
  };
}

describe('reading the account (THM-8b)', () => {
  it("takes the account's value over the device's copy", async () => {
    const t = setup({ theme: 'fjord' }, { saved: 'daylight' });
    expect(await t.sync.sync()).toBe('set');
    expect(t.dev.saved).toBe('fjord');
    expect(t.adopted).toEqual(['fjord']);
    expect(t.account.writes).toEqual([]);
  });

  it('changes nothing when the device already shows the account value', async () => {
    const t = setup({ theme: 'system' }, { saved: 'system' });
    expect(await t.sync.sync()).toBe('set');
    expect(t.adopted).toEqual([]);
  });

  it('keeps a value it does not know, and does not overwrite it', async () => {
    const t = setup({ theme: 'some-future-theme' }, { saved: 'onyx' });
    expect(await t.sync.sync()).toBe('unset');
    expect(t.dev.saved).toBe('onyx');
    expect(t.adopted).toEqual([]);
    expect(t.account.stored()).toBe('some-future-theme');
  });

  it("sends a pending change before reading, so the device's newer choice wins", async () => {
    const t = setup({ theme: 'fjord' }, { saved: 'nocturne', pending: true });
    expect(await t.sync.sync()).toBe('set');
    expect(t.account.stored()).toBe('nocturne');
    expect(t.dev.pending).toBe(false);
    expect(t.adopted).toEqual([]);
  });

  it('does not undo a choice made while the read was in flight', async () => {
    let release: (value: string | undefined) => void = () => {};
    const slow: ThemePreferenceService = {
      read: () => new Promise(resolve => (release = resolve)),
      write: async () => {},
    };
    const t = setup({}, { saved: 'dark' }, slow);
    const reading = t.sync.sync();
    const choosing = t.sync.choose('graphite');
    release('fjord');
    await reading;
    await choosing;
    expect(t.adopted).toEqual([]);
  });
});

describe('seeding an empty account (THM-8e)', () => {
  it("writes the device's own saved choice once", async () => {
    const t = setup({}, { saved: 'dusk' });
    expect(await t.sync.sync()).toBe('set');
    expect(t.account.writes).toEqual(['dusk']);
    expect(t.dev.pending).toBe(false);
  });

  it('writes nothing for a device that never chose', async () => {
    const t = setup({}, { saved: null });
    expect(await t.sync.sync()).toBe('unset');
    expect(t.account.writes).toEqual([]);
  });
});

describe('writing a choice (THM-8d)', () => {
  it('writes the choice and clears the pending mark', async () => {
    const t = setup({});
    await t.sync.choose('charcoal');
    expect(t.account.stored()).toBe('charcoal');
    expect(t.dev.pending).toBe(false);
    expect(t.sync.accountState()).toBe('set');
  });

  it('keeps the mark when the hub does not answer, and sends it at the next sync', async () => {
    const t = setup({ failing: true }, { saved: 'solar-dark' });
    await t.sync.choose('solar-dark');
    expect(t.dev.pending).toBe(true);
    t.account.set({ failing: false, theme: 'light' });
    await t.sync.sync();
    expect(t.account.stored()).toBe('solar-dark');
    expect(t.dev.pending).toBe(false);
  });

  it('a write that times out counts as no answer', async () => {
    const hanging: ThemePreferenceService = {
      read: async () => undefined,
      write: () => new Promise(() => {}),
    };
    const t = setup({}, {}, hanging);
    await t.sync.choose('onyx');
    expect(t.dev.pending).toBe(true);
  });

  it('sends only the last of several quick choices', async () => {
    const t = setup({});
    void t.sync.choose('fjord');
    void t.sync.choose('onyx');
    await t.sync.choose('dusk');
    expect(t.account.writes).toEqual(['dusk']);
  });

  it('writes the untouched default too (the onboarding step, THM-9c)', async () => {
    const t = setup({});
    await t.sync.choose('system');
    expect(t.account.stored()).toBe('system');
  });
});

describe('a hub without account preferences (THM-8f)', () => {
  it('is local only: no write, no mark, no error', async () => {
    const t = setup({ unavailable: true }, { saved: 'fjord' });
    expect(await t.sync.sync()).toBe('unavailable');
    await expect(t.sync.choose('onyx')).resolves.toBeUndefined();
    expect(t.dev.pending).toBe(false);
    expect(t.account.writes).toEqual([]);
  });

  it('asks again at the next sync (a sign-in)', async () => {
    const t = setup({ unavailable: true }, { saved: 'fjord' });
    await t.sync.sync();
    t.account.set({ unavailable: false, theme: 'daylight' });
    expect(await t.sync.sync()).toBe('set');
    expect(t.adopted).toEqual(['daylight']);
  });

  it('a read that fails without an answer leaves the device as it was', async () => {
    const t = setup({ failing: true }, { saved: 'fjord' });
    expect(await t.sync.sync()).toBe('unknown');
    expect(t.dev.saved).toBe('fjord');
    expect(t.adopted).toEqual([]);
  });
});

describe('refreshing when the page is shown again (THM-8c)', () => {
  it('reads again only after 60 s', async () => {
    const t = setup({ theme: 'fjord' }, { saved: 'fjord' });
    await t.sync.sync();
    t.account.set({ theme: 'onyx' });
    t.advance(30_000);
    await t.sync.refreshIfStale();
    expect(t.adopted).toEqual([]);
    t.advance(31_000);
    await t.sync.refreshIfStale();
    expect(t.adopted).toEqual(['onyx']);
  });
});

describe('the live service', () => {
  it.each([401, 403, 404, 405, 501])(
    'reads HTTP %i as "no account preferences here"',
    async status => {
      const service = createLiveThemePreferenceService({
        getUserPreferences: () => Promise.reject(Object.assign(new Error('x'), { status })),
        updateUserPreferences: () => Promise.reject(Object.assign(new Error('x'), { status })),
      });
      await expect(service.read()).rejects.toBeInstanceOf(ThemePreferenceUnavailable);
      await expect(service.write('dark')).rejects.toBeInstanceOf(ThemePreferenceUnavailable);
    },
  );

  it('reads a 5xx as a failure without an answer', async () => {
    const service = createLiveThemePreferenceService({
      getUserPreferences: () => Promise.reject(Object.assign(new Error('x'), { status: 503 })),
      updateUserPreferences: async () => ({}),
    });
    const error = await service.read().catch((e: unknown) => e);
    expect(error).not.toBeInstanceOf(ThemePreferenceUnavailable);
  });

  it('writes the theme field alone', async () => {
    const update = vi.fn(async () => ({}));
    const service = createLiveThemePreferenceService({
      getUserPreferences: async () =>
        ({ theme: 'fjord', auto_show_inbox: true }) as { theme: string },
      updateUserPreferences: update,
    });
    expect(await service.read()).toBe('fjord');
    await service.write('nocturne');
    expect(update).toHaveBeenCalledWith({ theme: 'nocturne' });
  });
});

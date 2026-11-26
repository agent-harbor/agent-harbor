/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ui.motion` and `ui.motionSpeed` as account preferences
 * (specs/Design-System/Themes.md THM-8l): the theme's sync rules
 * (theme-account-sync.test.ts) for both keys, wired to the motion helper,
 * the device's copies in `ah.ui.motion` / `ah.ui.motionSpeed`, and the root.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import {
  motionSetting,
  motionSpeed,
  setMotionSetting,
  setMotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion';

import {
  AccountPreferenceUnavailable,
  type AccountPreferenceService,
} from '../account-preference-sync';
import {
  createLiveMotionPreferenceServices,
  startMotionAccountSync,
  type MotionAccountSync,
} from '../motion-account-sync';

/** An account in memory: its fields, the writes it got, and whether it keeps preferences. */
function hub(fields: Record<string, string> = {}, options: { unavailable?: boolean } = {}) {
  const writes: Record<string, string>[] = [];
  const service = <T extends string>(field: string): AccountPreferenceService<T> => ({
    read: async () => {
      if (options.unavailable) throw new AccountPreferenceUnavailable();
      return fields[field];
    },
    write: async value => {
      if (options.unavailable) throw new AccountPreferenceUnavailable();
      fields[field] = value;
      writes.push({ [field]: value });
    },
  });
  return {
    fields,
    writes,
    services: {
      motion: service<'system' | 'on' | 'off'>('motion'),
      speed: service<'slow' | 'normal' | 'fast'>('motion_speed'),
    },
  };
}

const root = () => document.documentElement;
let running: MotionAccountSync | undefined;

async function start(account: ReturnType<typeof hub>) {
  running = startMotionAccountSync(account.services, { timeoutMs: 50 });
  await Promise.all([running.motion?.sync(), running.speed?.sync()]);
  return running;
}

/** Lets queued writes settle. */
const settle = () => new Promise(resolve => setTimeout(resolve, 0));

describe('ui.motion and ui.motionSpeed sync as ui.theme does (THM-8l)', () => {
  beforeEach(() => {
    localStorage.clear();
    window.history.replaceState(null, '', '/');
  });

  afterEach(() => {
    running?.stop();
    running = undefined;
    setMotionSetting('system');
    setMotionSpeed('normal');
    localStorage.clear();
    window.history.replaceState(null, '', '/');
  });

  it("takes the account's values over the device's copies and shows them, writing nothing back", async () => {
    localStorage.setItem('ah.ui.motion', 'on');
    localStorage.setItem('ah.ui.motionSpeed', 'slow');
    const account = hub({ motion: 'off', motion_speed: 'fast' });
    await start(account);
    expect(motionSetting()).toBe('off');
    expect(motionSpeed()).toBe('fast');
    expect(localStorage.getItem('ah.ui.motion')).toBe('off');
    expect(localStorage.getItem('ah.ui.motionSpeed')).toBe('fast');
    expect(root().getAttribute('data-motion')).toBe('off');
    expect(root().style.getPropertyValue('--motion-scale')).toBe('0.6');
    await settle();
    expect(account.writes).toEqual([]);
  });

  it('keeps a value it does not know, and does not overwrite it', async () => {
    localStorage.setItem('ah.ui.motion', 'on');
    const account = hub({ motion: 'sometimes', motion_speed: 'warp' });
    const sync = await start(account);
    expect(sync.motion!.accountState()).toBe('unset');
    expect(sync.speed!.accountState()).toBe('unset');
    expect(account.fields).toEqual({ motion: 'sometimes', motion_speed: 'warp' });
    expect(account.writes).toEqual([]);
    expect(localStorage.getItem('ah.ui.motion')).toBe('on');
  });

  it("sends a pending change before reading, so the device's newer choice wins", async () => {
    localStorage.setItem('ah.ui.motion', 'off');
    localStorage.setItem('ah.ui.motion.pending', '1');
    localStorage.setItem('ah.ui.motionSpeed', 'slow');
    localStorage.setItem('ah.ui.motionSpeed.pending', '1');
    const account = hub({ motion: 'on', motion_speed: 'fast' });
    await start(account);
    expect(account.fields).toEqual({ motion: 'off', motion_speed: 'slow' });
    expect(localStorage.getItem('ah.ui.motion.pending')).toBeNull();
    expect(localStorage.getItem('ah.ui.motionSpeed.pending')).toBeNull();
  });

  it("seeds an empty account from the device's own saved choice, and from nothing else", async () => {
    localStorage.setItem('ah.ui.motionSpeed', 'slow');
    const account = hub();
    await start(account);
    expect(account.fields).toEqual({ motion_speed: 'slow' });
  });

  it("writes the user's choice of each setting, and that field alone", async () => {
    const account = hub({ motion: 'system', motion_speed: 'normal' });
    await start(account);
    setMotionSetting('off');
    setMotionSpeed('fast');
    await settle();
    expect(account.writes).toEqual([{ motion: 'off' }, { motion_speed: 'fast' }]);
    expect(localStorage.getItem('ah.ui.motion.pending')).toBeNull();
    // After stop, a choice stays on the device.
    running!.stop();
    setMotionSetting('on');
    await settle();
    expect(account.fields['motion']).toBe('off');
    expect(localStorage.getItem('ah.ui.motion')).toBe('on');
  });

  it('a hub without account preferences is local only: no write, no mark, no error', async () => {
    const account = hub({}, { unavailable: true });
    const sync = await start(account);
    expect(sync.motion!.accountState()).toBe('unavailable');
    setMotionSetting('off');
    setMotionSpeed('slow');
    await settle();
    expect(account.writes).toEqual([]);
    expect(localStorage.getItem('ah.ui.motion.pending')).toBeNull();
    expect(localStorage.getItem('ah.ui.motion')).toBe('off');
  });

  it('a page pinned by ?motion= or ?motionSpeed= does not sync that setting', async () => {
    window.history.replaceState(null, '', '/?motion=off');
    const account = hub({ motion: 'on', motion_speed: 'fast' });
    const sync = await start(account);
    expect(sync.motion).toBeUndefined();
    expect(sync.speed).toBeDefined();
    expect(motionSpeed()).toBe('fast');
  });
});

describe('the live services', () => {
  it('read and write the motion and motion_speed fields alone', async () => {
    const update = vi.fn(async () => ({}));
    const services = createLiveMotionPreferenceServices({
      getUserPreferences: async () => ({ theme: 'fjord', motion: 'off', motion_speed: 'slow' }),
      updateUserPreferences: update,
    });
    expect(await services.motion.read()).toBe('off');
    expect(await services.speed.read()).toBe('slow');
    await services.motion.write('on');
    await services.speed.write('fast');
    expect(update.mock.calls).toEqual([[{ motion: 'on' }], [{ motion_speed: 'fast' }]]);
  });

  it('read a 404 as "no account preferences here"', async () => {
    const services = createLiveMotionPreferenceServices({
      getUserPreferences: async () => {
        throw Object.assign(new Error('not found'), { status: 404 });
      },
      updateUserPreferences: async () => ({}),
    });
    await expect(services.speed.read()).rejects.toBeInstanceOf(AccountPreferenceUnavailable);
  });
});

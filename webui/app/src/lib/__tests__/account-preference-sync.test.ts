/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The generic `ui.*` account sync (specs/Design-System/Themes.md THM-8l): the
 * rules theme-account-sync.test.ts checks for `ui.theme` hold for any
 * account preference; here `ui.motion` (System/On/Off) and its field.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  ACCOUNT_UI_PREFERENCE_FIELDS,
  createAccountPreferenceSync,
  createLiveAccountPreferenceService,
  type AccountPreferenceService,
} from '../account-preference-sync';

type Motion = 'system' | 'on' | 'off';
const parseMotion = (raw: unknown): Motion | undefined =>
  raw === 'system' || raw === 'on' || raw === 'off' ? raw : undefined;

function motionSync(account: { value?: string }, saved: Motion | null, pending = false) {
  const store = { saved, pending };
  const adopted: Motion[] = [];
  const service: AccountPreferenceService<Motion> = {
    read: async () => account.value,
    write: async value => {
      account.value = value;
    },
  };
  const sync = createAccountPreferenceSync<Motion>({
    service,
    parse: parseMotion,
    device: {
      saved: () => store.saved,
      save: value => {
        store.saved = value;
      },
      pending: () => store.pending,
      setPending: next => {
        store.pending = next;
      },
    },
    adopt: value => adopted.push(value),
    timeoutMs: 50,
  });
  return { sync, store, adopted, account };
}

describe('ui.motion syncs as ui.theme does (THM-8l)', () => {
  it('keeps each preference in its own field', () => {
    expect(ACCOUNT_UI_PREFERENCE_FIELDS).toEqual({
      'ui.theme': 'theme',
      'ui.motion': 'motion',
      'ui.motionSpeed': 'motion_speed',
      'ui.locale': 'locale',
    });
  });

  it("takes the account's value", async () => {
    const t = motionSync({ value: 'off' }, 'on');
    expect(await t.sync.sync()).toBe('set');
    expect(t.adopted).toEqual(['off']);
    expect(t.store.saved).toBe('off');
  });

  it('seeds an empty account from the device and sends a pending change first', async () => {
    const seeded = motionSync({}, 'off');
    await seeded.sync.sync();
    expect(seeded.account.value).toBe('off');
    const pending = motionSync({ value: 'on' }, 'off', true);
    await pending.sync.sync();
    expect(pending.account.value).toBe('off');
    expect(pending.adopted).toEqual([]);
  });

  it('the live service reads and writes the motion field alone', async () => {
    const update = vi.fn(async () => ({}));
    const service = createLiveAccountPreferenceService<Motion>(
      {
        getUserPreferences: async () => ({ theme: 'fjord', motion: 'off' }),
        updateUserPreferences: update,
      },
      'ui.motion',
    );
    expect(await service.read()).toBe('off');
    await service.write('on');
    expect(update).toHaveBeenCalledWith({ motion: 'on' });
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `ui.motion` and `ui.motionSpeed` as account preferences
 * (specs/Design-System/Themes.md THM-8l): the generic `ui.*` account sync
 * (./account-preference-sync), once per setting, wired as `ThemeProvider`
 * wires `ui.theme`. The device's copies are `ah.ui.motion` and
 * `ah.ui.motionSpeed` (with their `.pending` marks); a value the account gives
 * is shown through `setMotionSetting` / `setMotionSpeed` with
 * `{ fromAccount: true }`, and every choice the user makes
 * (`onMotionChoice`) is written to the account. A page pinned by `?motion=`
 * or `?motionSpeed=` does not sync that setting.
 */

import {
  onMotionChoice,
  setMotionSetting,
  setMotionSpeed,
  type MotionSetting,
  type MotionSpeed,
} from '@agent-harbor/webui-shared/lib/motion';
import { MOTION_SETTINGS, MOTION_SPEEDS } from '@agent-harbor/webui-shared/lib/motion-setting';
import {
  hasMotionUrlOverride,
  readSavedMotionSetting,
  readSavedMotionSpeedSetting,
  readUiSyncPending,
  saveMotionSetting,
  saveMotionSpeedSetting,
  saveUiSyncPending,
} from '@agent-harbor/webui-shared/lib/ui-settings';

import {
  createAccountPreferenceSync,
  createLiveAccountPreferenceService,
  type AccountPreferenceService,
  type AccountPreferenceSync,
  type AccountPreferenceSyncOptions,
  type UserPreferencesClient,
} from './account-preference-sync';

/** The account services of the two settings. */
export interface MotionPreferenceServices {
  motion: AccountPreferenceService<MotionSetting>;
  speed: AccountPreferenceService<MotionSpeed>;
}

/** `system`, `on` or `off`; anything else is `undefined`. */
export function knownMotionSetting(value: unknown): MotionSetting | undefined {
  return MOTION_SETTINGS.find(choice => choice.id === value)?.id;
}

/** `slow`, `normal` or `fast`; anything else is `undefined`. */
export function knownMotionSpeed(value: unknown): MotionSpeed | undefined {
  return MOTION_SPEEDS.find(speed => speed.id === value)?.id;
}

/** The live services: the `motion` and `motion_speed` fields of `/api/v1/user/preferences`. */
export function createLiveMotionPreferenceServices(
  client: UserPreferencesClient,
): MotionPreferenceServices {
  return {
    motion: createLiveAccountPreferenceService<MotionSetting>(client, 'ui.motion'),
    speed: createLiveAccountPreferenceService<MotionSpeed>(client, 'ui.motionSpeed'),
  };
}

/** The options a test may override (timeouts, the clock). */
type Tuning = Pick<AccountPreferenceSyncOptions<string>, 'timeoutMs' | 'refreshAfterMs' | 'now'>;

export interface MotionAccountSync {
  /** The sync of each setting that is not pinned by the URL. */
  motion: AccountPreferenceSync<MotionSetting> | undefined;
  speed: AccountPreferenceSync<MotionSpeed> | undefined;
  /** Reads both again when the last read is stale (the page shown again, THM-8c). */
  refreshIfStale(): Promise<void>;
  /** Stops writing the user's choices to the account. */
  stop(): void;
}

/**
 * Starts keeping `ui.motion` and `ui.motionSpeed` in step with the account,
 * reading each once now.
 */
export function startMotionAccountSync(
  services: MotionPreferenceServices,
  tuning: Tuning = {},
): MotionAccountSync {
  const motion = hasMotionUrlOverride('ui.motion')
    ? undefined
    : createAccountPreferenceSync<MotionSetting>({
        ...tuning,
        service: services.motion,
        parse: knownMotionSetting,
        device: {
          saved: readSavedMotionSetting,
          save: saveMotionSetting,
          pending: () => readUiSyncPending('ui.motion'),
          setPending: pending => saveUiSyncPending('ui.motion', pending),
        },
        adopt: value => setMotionSetting(value, { fromAccount: true }),
      });
  const speed = hasMotionUrlOverride('ui.motionSpeed')
    ? undefined
    : createAccountPreferenceSync<MotionSpeed>({
        ...tuning,
        service: services.speed,
        parse: knownMotionSpeed,
        device: {
          saved: readSavedMotionSpeedSetting,
          save: saveMotionSpeedSetting,
          pending: () => readUiSyncPending('ui.motionSpeed'),
          setPending: pending => saveUiSyncPending('ui.motionSpeed', pending),
        },
        adopt: value => setMotionSpeed(value, { fromAccount: true }),
      });
  const unsubscribe = onMotionChoice(choice => {
    if (choice.name === 'ui.motion') void motion?.choose(choice.value);
    else void speed?.choose(choice.value);
  });
  void motion?.sync();
  void speed?.sync();
  return {
    motion,
    speed,
    refreshIfStale: async () => {
      await Promise.all([motion?.refreshIfStale(), speed?.refreshIfStale()]);
    },
    stop: unsubscribe,
  };
}

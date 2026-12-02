/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's live services: the app's API client and the browser's
 * voice capture and audio playback.
 */

import { apiClient, telemetryBadgeClient, telemetryHealthClient } from '../../lib/api';
import { browserDeviceId, createBrowserPush } from '../../lib/push/browser-push';
import { createPushApi, devicePlatform } from '../../lib/push/push-devices';
import { createAssistantAudioPlayback } from '../../lib/voice/assistant-audio-playback';
import { startBrowserVoiceCapture } from '../../lib/voice/audio-capture';
import type { SettingsServices } from './services';

export function createLiveSettingsServices(): SettingsServices {
  return {
    api: apiClient,
    telemetryHealth: telemetryHealthClient,
    telemetryBadge: telemetryBadgeClient,
    push: {
      api: createPushApi(),
      browser: createBrowserPush(),
      deviceId: browserDeviceId(),
      platform: devicePlatform(navigator.userAgent, navigator.maxTouchPoints),
    },
    voice: {
      startCapture: options => startBrowserVoiceCapture(options),
      createPlayback: () => createAssistantAudioPlayback(),
    },
  };
}

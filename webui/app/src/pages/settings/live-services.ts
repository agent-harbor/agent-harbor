/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Settings page's live services: the app's API client and the browser's
 * voice capture and audio playback.
 */

import { apiClient, telemetryBadgeClient, telemetryHealthClient } from '../../lib/api';
import { createAssistantAudioPlayback } from '../../lib/voice/assistant-audio-playback';
import { startBrowserVoiceCapture } from '../../lib/voice/audio-capture';
import type { SettingsServices } from './services';

export function createLiveSettingsServices(): SettingsServices {
  return {
    api: apiClient,
    telemetryHealth: telemetryHealthClient,
    telemetryBadge: telemetryBadgeClient,
    voice: {
      startCapture: options => startBrowserVoiceCapture(options),
      createPlayback: () => createAssistantAudioPlayback(),
    },
  };
}

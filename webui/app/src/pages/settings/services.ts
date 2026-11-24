/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Settings page reaches (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ10): the API calls of its voice and extras panels,
 * and the browser's voice capture and assistant audio. The route supplies the
 * live set, the stories and tests a stand-in (`stand-ins/settings.ts`).
 */

import type { apiClient } from '../../lib/api';
import type { startBrowserVoiceCapture } from '../../lib/voice/audio-capture';
import type { createAssistantAudioPlayback } from '../../lib/voice/assistant-audio-playback';

/** The API calls the page makes. */
export type SettingsApi = Pick<
  typeof apiClient,
  | 'getUserPreferences'
  | 'updateUserPreferences'
  | 'getVoiceTtsBackends'
  | 'previewVoiceTts'
  | 'startVoiceCall'
  | 'pushVoiceCallChunk'
  | 'finalizeVoiceCall'
  | 'listExtras'
  | 'addExtra'
  | 'removeExtra'
  | 'getExtraDefaults'
  | 'setExtraDefaults'
  | 'getCapabilityPolicy'
  | 'listCapabilities'
  | 'listPolicyPresets'
  | 'previewCapabilityPolicy'
  | 'patchCapabilityPolicy'
  | 'listPendingSettlements'
  | 'settlePendingRequests'
>;

export interface SettingsServices {
  api: SettingsApi;
  voice: {
    /** Starts capturing the microphone for a call. */
    startCapture: typeof startBrowserVoiceCapture;
    /** The player of the assistant's spoken replies. */
    createPlayback: typeof createAssistantAudioPlayback;
  };
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Settings page reaches (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ10): the API calls of its voice and Extensions panels,
 * and the browser's voice capture and assistant audio. The route supplies the
 * live set, the stories and tests a stand-in (`stand-ins/settings.ts`).
 */

import type { TelemetryBadgeClient } from '@agent-harbor/webui-shared/services/telemetry-badge-client';
import type { TelemetryHealthClient } from '@agent-harbor/webui-shared/services/telemetry-health-client';

import type { BadgeClipboard } from '../../components/telemetry/TelemetryBadgeSettings';
import type { ThisDeviceDeps } from '../../lib/push/push-devices';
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
  | 'listExtensions'
  | 'addExtra'
  | 'removeExtra'
  | 'getExtensionDefaults'
  | 'setExtensionDefaults'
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
  /** The Telemetry tab's OpenTelemetry export health and self-test. */
  telemetryHealth: Pick<TelemetryHealthClient, 'getStatus' | 'runTestExport'>;
  /** The Public Badge tab's settings. */
  telemetryBadge: Pick<TelemetryBadgeClient, 'getConfig' | 'putConfig'>;
  /** The badge snippet's clipboard; absent: the browser's (`navigator.clipboard`). */
  clipboard?: BadgeClipboard | null;
  /** The Notifications tab's Web Push: the hub's routes, the browser, this device. */
  push: ThisDeviceDeps;
  voice: {
    /** Starts capturing the microphone for a call. */
    startCapture: typeof startBrowserVoiceCapture;
    /** The player of the assistant's spoken replies. */
    createPlayback: typeof createAssistantAudioPlayback;
  };
}

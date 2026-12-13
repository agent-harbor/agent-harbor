/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 12: Voice Channel ViewModel
 *
 * Pure presentation ViewModel for voice panel functionality.
 * Handles status icons, labels, colors, duration formatting,
 * and speaker labels for voice sessions.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**:
 * - specs/Voice-Channel.md § WebUI And Desktop Voice Surfaces: the call states
 *   (`VoiceCallConnectionState`).
 * - specs/Voice-Activation.md § Activation Modes: the microphone capture modes
 *   (`VoiceAudioMode`).
 *
 * **Usage**:
 * ```typescript
 * getVoiceStatusIcon('listening');       // 'mic'
 * getVoiceStatusLabel('thinking');       // 'Thinking'
 * getVoiceStatusColor('assistant-speaking'); // 'info'
 * formatVoiceDuration(125);             // '2:05'
 * getSpeakerLabel('user');              // 'You'
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Legacy voice status names used by older WebUI callers.
 */
export type LegacyVoiceStatus = 'idle' | 'listening' | 'processing' | 'speaking';

/** Persistent manager-call connection state rendered by the voice surface. */
export type VoiceCallConnectionState =
  | 'idle'
  | 'connecting'
  | 'listening'
  | 'user-speaking'
  | 'thinking'
  | 'assistant-speaking'
  | 'interrupted'
  | 'reconnecting'
  | 'ended'
  | 'error';

/**
 * Status of a voice session.
 *
 * This is the call-state vocabulary of Voice-Channel.md § WebUI And Desktop
 * Voice Surfaces. Use
 * `normalizeVoiceCallConnectionState` only at boundaries that still receive
 * legacy `processing` or `speaking` values.
 */
export type VoiceStatus = VoiceCallConnectionState;

/**
 * Speaker identity in a voice transcript.
 */
export type VoiceSpeaker = 'user' | 'agent';

/** WebUI microphone capture mode for manager voice calls. */
export type VoiceAudioMode = 'push-to-talk' | 'hold-to-talk' | 'always-on';

/** Browser permission state rendered by the voice surface. */
export type VoicePermissionState = 'granted' | 'prompt' | 'denied' | 'unavailable';

/** Screen/window context capture level exposed to the user. */
export type VoiceScreenContextMode = 'off' | 'metadata' | 'screenshot-ocr' | 'vision-summary';

/** Local voice backend runtime availability from health diagnostics. */
export type VoiceBackendAvailability = 'available' | 'unavailable';

/** Health metadata for one local voice backend. */
export interface VoiceBackendHealth {
  id: string;
  label: string;
  availability: VoiceBackendAvailability;
  reason?: string;
  requiresModel: boolean;
}

/** Render-ready backend selector state. */
export interface VoiceBackendSelectionVM {
  selectedBackendId: string | null;
  selectedBackendLabel: string;
  degraded: boolean;
  degradedReason: string | null;
  options: VoiceBackendOptionVM[];
}

/** Render-ready backend option. */
export interface VoiceBackendOptionVM extends VoiceBackendHealth {
  selected: boolean;
  statusLabel: string;
}

/** TTS voice metadata for one synthesis engine. */
export interface VoiceTtsVoice {
  id: string;
  label: string;
}

/** TTS engine metadata rendered by the WebUI selector. */
export interface VoiceTtsEngine {
  id: string;
  label: string;
  availability: VoiceBackendAvailability;
  reason?: string;
  voices: VoiceTtsVoice[];
}

/** Render-ready selected TTS engine/voice state. */
export interface VoiceTtsSelectionVM {
  selectedEngineId: string | null;
  selectedEngineLabel: string;
  selectedVoiceId: string | null;
  selectedVoiceLabel: string;
  degraded: boolean;
  degradedReason: string | null;
  engineOptions: VoiceTtsEngineOptionVM[];
  voiceOptions: VoiceTtsVoiceOptionVM[];
}

/** Render-ready TTS engine option. */
export interface VoiceTtsEngineOptionVM extends VoiceTtsEngine {
  selected: boolean;
  statusLabel: string;
}

/** Render-ready TTS voice option. */
export interface VoiceTtsVoiceOptionVM extends VoiceTtsVoice {
  selected: boolean;
}

/** Leader/wake phrase configuration for explicitly enabled always-on mode. */
export interface VoiceLeaderPhraseConfig {
  leaderPhrase: string;
  wakePhrase: string;
}

/** Render-ready leader/wake phrase state. */
export interface VoiceLeaderPhraseVM extends VoiceLeaderPhraseConfig {
  phrase: string;
  valid: boolean;
  validationMessage: string | null;
}

/** Persistent call state returned by the voice-call REST surface. */
export interface VoiceCallState {
  callId: string | null;
  connectionState: VoiceCallConnectionState;
  sourceLabel: string;
  nextSequence: number;
  completedTurns: number;
  closed: boolean;
  terminalReason?: string;
}

/** Render-ready call state summary. */
export interface VoiceCallStateVM {
  label: string;
  tone: 'muted' | 'success' | 'warning' | 'info' | 'error';
  detail: string;
  canInterrupt: boolean;
  canHangUp: boolean;
}

/** Render-ready permission prompt. */
export interface VoicePermissionPromptVM {
  id: 'microphone' | 'screen-context';
  label: string;
  state: VoicePermissionState;
  actionLabel: string;
  blocked: boolean;
}

// =============================================================================
// Constants
// =============================================================================

/** All valid voice statuses */
export const ALL_VOICE_CALL_CONNECTION_STATES: readonly VoiceCallConnectionState[] = [
  'idle',
  'connecting',
  'listening',
  'user-speaking',
  'thinking',
  'assistant-speaking',
  'interrupted',
  'reconnecting',
  'ended',
  'error',
] as const;

/** All valid voice statuses */
export const ALL_VOICE_STATUSES = ALL_VOICE_CALL_CONNECTION_STATES;

/** All valid speakers */
export const ALL_SPEAKERS: readonly VoiceSpeaker[] = ['user', 'agent'] as const;

/** All WebUI audio modes. */
export const ALL_VOICE_AUDIO_MODES: readonly VoiceAudioMode[] = [
  'push-to-talk',
  'hold-to-talk',
  'always-on',
] as const;

/** All screen-context capture modes. */
export const ALL_VOICE_SCREEN_CONTEXT_MODES: readonly VoiceScreenContextMode[] = [
  'off',
  'metadata',
  'screenshot-ocr',
  'vision-summary',
] as const;

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic icon name for a voice session status.
 *
 * @param status - Voice session status
 * @returns Semantic icon name
 */
export function getVoiceStatusIcon(status: VoiceStatus): string {
  switch (status) {
    case 'idle':
    case 'ended':
      return 'mic-off';
    case 'connecting':
    case 'thinking':
    case 'reconnecting':
      return 'loader';
    case 'listening':
    case 'user-speaking':
      return 'mic';
    case 'assistant-speaking':
      return 'volume-2';
    case 'interrupted':
      return 'pause-circle';
    case 'error':
      return 'alert-triangle';
    default:
      return 'mic-off';
  }
}

/**
 * Returns a human-readable label for a voice session status.
 *
 * @param status - Voice session status
 * @returns Display label
 */
export function getVoiceStatusLabel(status: VoiceStatus): string {
  switch (status) {
    case 'idle':
      return 'Idle';
    case 'connecting':
      return 'Connecting';
    case 'listening':
      return 'Listening';
    case 'user-speaking':
      return 'User speaking';
    case 'thinking':
      return 'Thinking';
    case 'assistant-speaking':
      return 'Assistant speaking';
    case 'interrupted':
      return 'Interrupted';
    case 'reconnecting':
      return 'Reconnecting';
    case 'ended':
      return 'Ended';
    case 'error':
      return 'Error';
    default:
      return 'Unknown';
  }
}

/**
 * Returns a semantic color name for a voice session status.
 *
 * @param status - Voice session status
 * @returns Semantic color name
 */
export function getVoiceStatusColor(status: VoiceStatus): string {
  switch (status) {
    case 'idle':
    case 'ended':
      return 'muted';
    case 'listening':
    case 'user-speaking':
      return 'success';
    case 'connecting':
    case 'thinking':
    case 'reconnecting':
      return 'warning';
    case 'assistant-speaking':
    case 'interrupted':
      return 'info';
    case 'error':
      return 'error';
    default:
      return 'muted';
  }
}

/**
 * Converts older WebUI status names to the persistent-call vocabulary.
 */
export function normalizeVoiceCallConnectionState(
  status: VoiceCallConnectionState | LegacyVoiceStatus,
): VoiceCallConnectionState {
  switch (status) {
    case 'processing':
      return 'thinking';
    case 'speaking':
      return 'assistant-speaking';
    default:
      return status;
  }
}

/**
 * Formats a duration in seconds to a human-readable string.
 *
 * @param seconds - Duration in seconds
 * @returns Formatted duration string (e.g., "2:05", "1:23:45")
 */
export function formatVoiceDuration(seconds: number): string {
  if (seconds < 0) {
    return '0:00';
  }

  const totalSeconds = Math.floor(seconds);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const secs = totalSeconds % 60;

  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, '0')}:${String(secs).padStart(2, '0')}`;
  }

  return `${minutes}:${String(secs).padStart(2, '0')}`;
}

/**
 * Returns a human-readable label for a speaker.
 *
 * @param speaker - Speaker identity
 * @returns Display label
 */
export function getSpeakerLabel(speaker: VoiceSpeaker): string {
  switch (speaker) {
    case 'user':
      return 'You';
    case 'agent':
      return 'Agent';
    default:
      return 'Unknown';
  }
}

/**
 * Returns a human-readable label for a WebUI audio mode.
 */
export function getVoiceAudioModeLabel(mode: VoiceAudioMode): string {
  switch (mode) {
    case 'push-to-talk':
      return 'Push-to-talk';
    case 'hold-to-talk':
      return 'Hold-to-talk';
    case 'always-on':
      return 'Always-on';
    default:
      return 'Voice';
  }
}

/**
 * Returns a short operational description for a WebUI audio mode.
 */
export function getVoiceAudioModeDescription(mode: VoiceAudioMode): string {
  switch (mode) {
    case 'push-to-talk':
      return 'Single turn';
    case 'hold-to-talk':
      return 'Held capture';
    case 'always-on':
      return 'Leader wake';
    default:
      return '';
  }
}

/**
 * Returns a human-readable screen-context mode label.
 */
export function getVoiceScreenContextModeLabel(mode: VoiceScreenContextMode): string {
  switch (mode) {
    case 'off':
      return 'Screen off';
    case 'metadata':
      return 'Metadata only';
    case 'screenshot-ocr':
      return 'Screenshot/OCR';
    case 'vision-summary':
      return 'Vision summary';
    default:
      return 'Screen context';
  }
}

/**
 * Builds render-ready leader/wake phrase state for always-on mode.
 */
export function buildVoiceLeaderPhraseVM(
  config: Partial<VoiceLeaderPhraseConfig> = {},
): VoiceLeaderPhraseVM {
  const leaderPhrase = (config.leaderPhrase ?? 'Harbor').trim();
  const wakePhrase = (config.wakePhrase ?? 'please').trim();
  const valid = leaderPhrase.length > 0 && wakePhrase.length > 0;

  return {
    leaderPhrase,
    wakePhrase,
    phrase: valid ? `${leaderPhrase}, ${wakePhrase}` : '',
    valid,
    validationMessage: valid ? null : 'Leader and wake phrases are required',
  };
}

/**
 * Builds render-ready browser permission prompts without calling browser APIs.
 */
export function buildVoicePermissionPrompts(
  microphone: VoicePermissionState,
  screenContext: VoicePermissionState,
): VoicePermissionPromptVM[] {
  return [
    {
      id: 'microphone',
      label: permissionLabel('Microphone', microphone),
      state: microphone,
      actionLabel: permissionActionLabel(microphone),
      blocked: microphone === 'denied' || microphone === 'unavailable',
    },
    {
      id: 'screen-context',
      label: permissionLabel('Screen context', screenContext),
      state: screenContext,
      actionLabel: permissionActionLabel(screenContext),
      blocked: screenContext === 'denied' || screenContext === 'unavailable',
    },
  ];
}

/**
 * Builds render-ready persistent call state for the voice surface.
 */
export function buildVoiceCallStateVM(call: VoiceCallState): VoiceCallStateVM {
  const label = getVoiceCallConnectionLabel(call.connectionState);
  const tone = getVoiceCallConnectionTone(call.connectionState);
  const callPart = call.callId ? `Call ${call.callId}` : 'No active call';
  const turnPart = `${call.completedTurns} turn${call.completedTurns === 1 ? '' : 's'}`;
  const sequencePart = call.closed ? 'closed' : `next chunk ${call.nextSequence}`;
  const reasonPart = call.terminalReason ? `; ${call.terminalReason}` : '';

  return {
    label,
    tone,
    detail: `${callPart} · ${call.sourceLabel} · ${turnPart} · ${sequencePart}${reasonPart}`,
    canInterrupt: call.connectionState === 'assistant-speaking',
    canHangUp:
      Boolean(call.callId) &&
      !call.closed &&
      !['idle', 'ended', 'error'].includes(call.connectionState),
  };
}

/**
 * Builds local voice backend selection state from no-load health data.
 *
 * The selected backend remains visible even when unavailable so the UI can show
 * degraded state without triggering model/provider construction.
 */
export function buildVoiceBackendSelectionVM(
  backends: readonly VoiceBackendHealth[],
  selectedBackendId: string | null,
): VoiceBackendSelectionVM {
  const selected =
    backends.find(backend => backend.id === selectedBackendId) ??
    backends.find(backend => backend.availability === 'available') ??
    null;
  const degraded = selected ? selected.availability !== 'available' : backends.length > 0;
  const degradedReason = degraded
    ? (selected?.reason ?? 'Selected voice backend is unavailable')
    : null;

  return {
    selectedBackendId: selected?.id ?? null,
    selectedBackendLabel: selected?.label ?? 'No voice backend',
    degraded,
    degradedReason,
    options: backends.map(backend => ({
      ...backend,
      selected: selected?.id === backend.id,
      statusLabel: backend.availability === 'available' ? 'available' : 'unavailable',
    })),
  };
}

/**
 * Builds TTS engine/voice selector state from no-load availability data.
 */
export function buildVoiceTtsSelectionVM(
  engines: readonly VoiceTtsEngine[],
  selectedEngineId: string | null,
  selectedVoiceId: string | null,
): VoiceTtsSelectionVM {
  const selectedEngine =
    engines.find(engine => engine.id === selectedEngineId) ??
    engines.find(engine => engine.availability === 'available') ??
    engines[0] ??
    null;
  const selectedVoice =
    selectedEngine?.voices.find(voice => voice.id === selectedVoiceId) ??
    selectedEngine?.voices[0] ??
    null;
  const degraded = selectedEngine
    ? selectedEngine.availability !== 'available' || selectedEngine.voices.length === 0
    : engines.length > 0;
  const degradedReason = degraded
    ? (selectedEngine?.reason ??
      (selectedEngine?.voices.length === 0
        ? 'Selected TTS engine has no configured voices'
        : 'Selected TTS engine is unavailable'))
    : null;

  return {
    selectedEngineId: selectedEngine?.id ?? null,
    selectedEngineLabel: selectedEngine?.label ?? 'No TTS engine',
    selectedVoiceId: selectedVoice?.id ?? null,
    selectedVoiceLabel: selectedVoice?.label ?? 'No voice',
    degraded,
    degradedReason,
    engineOptions: engines.map(engine => ({
      ...engine,
      selected: engine.id === selectedEngine?.id,
      statusLabel: engine.availability === 'available' ? 'available' : 'unavailable',
    })),
    voiceOptions: (selectedEngine?.voices ?? []).map(voice => ({
      ...voice,
      selected: voice.id === selectedVoice?.id,
    })),
  };
}

function getVoiceCallConnectionLabel(state: VoiceCallConnectionState): string {
  switch (state) {
    case 'idle':
      return 'Idle';
    case 'connecting':
      return 'Connecting';
    case 'listening':
      return 'Listening';
    case 'user-speaking':
      return 'User speaking';
    case 'thinking':
      return 'Thinking';
    case 'assistant-speaking':
      return 'Assistant speaking';
    case 'interrupted':
      return 'Interrupted';
    case 'reconnecting':
      return 'Reconnecting';
    case 'ended':
      return 'Ended';
    case 'error':
      return 'Error';
    default:
      return 'Unknown';
  }
}

function getVoiceCallConnectionTone(state: VoiceCallConnectionState): VoiceCallStateVM['tone'] {
  switch (state) {
    case 'idle':
    case 'ended':
      return 'muted';
    case 'listening':
    case 'user-speaking':
      return 'success';
    case 'connecting':
    case 'thinking':
    case 'reconnecting':
      return 'warning';
    case 'assistant-speaking':
    case 'interrupted':
      return 'info';
    case 'error':
      return 'error';
    default:
      return 'muted';
  }
}

function permissionLabel(prefix: string, state: VoicePermissionState): string {
  switch (state) {
    case 'granted':
      return `${prefix} granted`;
    case 'prompt':
      return `${prefix} needs permission`;
    case 'denied':
      return `${prefix} blocked`;
    case 'unavailable':
      return `${prefix} unavailable`;
    default:
      return prefix;
  }
}

function permissionActionLabel(state: VoicePermissionState): string {
  switch (state) {
    case 'granted':
      return 'Ready';
    case 'prompt':
      return 'Allow';
    case 'denied':
      return 'Open browser settings';
    case 'unavailable':
      return 'Unavailable';
    default:
      return 'Check';
  }
}

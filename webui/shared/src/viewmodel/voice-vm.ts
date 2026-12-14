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

import { format, t, tn } from '../l10n';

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
      return format(t({ ctx: 'voice call state' })`Idle`);
    case 'connecting':
      return format(t({ ctx: 'voice call state' })`Connecting`);
    case 'listening':
      return format(t({ ctx: 'voice call state' })`Listening`);
    case 'user-speaking':
      return format(t({ ctx: 'voice call state' })`User speaking`);
    case 'thinking':
      return format(t({ ctx: 'voice call state' })`Thinking`);
    case 'assistant-speaking':
      return format(t({ ctx: 'voice call state' })`Assistant speaking`);
    case 'interrupted':
      return format(t({ ctx: 'voice call state' })`Interrupted`);
    case 'reconnecting':
      return format(t({ ctx: 'voice call state' })`Reconnecting`);
    case 'ended':
      return format(t({ ctx: 'voice call state' })`Ended`);
    case 'error':
      return format(t({ ctx: 'voice call state' })`Error`);
    default:
      return unknownLabel();
  }
}

/** The label of a voice state or speaker this module does not know. */
function unknownLabel(): string {
  return format(t({ ctx: 'voice state or speaker' })`Unknown`);
}

/** The status label of a voice backend or TTS engine option, by its availability. */
function availabilityLabel(availability: VoiceBackendAvailability): string {
  return availability === 'available'
    ? format(t({ ctx: 'voice backend availability' })`available`)
    : format(t({ ctx: 'voice backend availability' })`unavailable`);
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
      return format(t({ ctx: 'voice transcript speaker' })`You`);
    case 'agent':
      return format(t({ ctx: 'voice transcript speaker' })`Agent`);
    default:
      return unknownLabel();
  }
}

/**
 * Returns a human-readable label for a WebUI audio mode.
 */
export function getVoiceAudioModeLabel(mode: VoiceAudioMode): string {
  switch (mode) {
    case 'push-to-talk':
      return format(t({ ctx: 'microphone mode' })`Push-to-talk`);
    case 'hold-to-talk':
      return format(t({ ctx: 'microphone mode' })`Hold-to-talk`);
    case 'always-on':
      return format(t({ ctx: 'microphone mode' })`Always-on`);
    default:
      return format(t({ ctx: 'microphone mode' })`Voice`);
  }
}

/**
 * Returns a short operational description for a WebUI audio mode.
 */
export function getVoiceAudioModeDescription(mode: VoiceAudioMode): string {
  switch (mode) {
    case 'push-to-talk':
      return format(t({ comment: 'Describes the push-to-talk microphone mode' })`Single turn`);
    case 'hold-to-talk':
      return format(t({ comment: 'Describes the hold-to-talk microphone mode' })`Held capture`);
    case 'always-on':
      return format(
        t({
          comment:
            'Describes the always-on microphone mode, which listens for a spoken leader phrase',
        })`Leader wake`,
      );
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
      return format(t({ ctx: 'screen-context mode' })`Screen off`);
    case 'metadata':
      return format(t({ ctx: 'screen-context mode' })`Metadata only`);
    case 'screenshot-ocr':
      return format(t({ ctx: 'screen-context mode' })`Screenshot/OCR`);
    case 'vision-summary':
      return format(t({ ctx: 'screen-context mode' })`Vision summary`);
    default:
      return format(t({ ctx: 'screen-context mode' })`Screen context`);
  }
}

/**
 * Builds render-ready leader/wake phrase state for always-on mode.
 */
export function buildVoiceLeaderPhraseVM(
  config: Partial<VoiceLeaderPhraseConfig> = {},
): VoiceLeaderPhraseVM {
  // The default phrases are spoken commands the recognizer matches, not labels.
  const leaderPhrase = (config.leaderPhrase ?? 'Harbor').trim();
  const wakePhrase = (config.wakePhrase ?? 'please').trim();
  const valid = leaderPhrase.length > 0 && wakePhrase.length > 0;

  return {
    leaderPhrase,
    wakePhrase,
    phrase: valid ? `${leaderPhrase}, ${wakePhrase}` : '',
    valid,
    validationMessage: valid ? null : format(t`Leader and wake phrases are required`),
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
      label: permissionLabel('microphone', microphone),
      state: microphone,
      actionLabel: permissionActionLabel(microphone),
      blocked: microphone === 'denied' || microphone === 'unavailable',
    },
    {
      id: 'screen-context',
      label: permissionLabel('screen-context', screenContext),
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
  const callId = call.callId;
  const callPart = callId
    ? format(t({ comment: 'Voice call detail; callId: the call identifier' })`Call ${callId}`)
    : format(t`No active call`);
  const turns = call.completedTurns;
  const turnPart = format(
    tn(
      '{$turns} turn',
      '{$turns} turns',
      { turns },
      {
        comment: 'Voice call detail; turns: completed conversation turns',
      },
    ),
  );
  // Pre-formatted, so a long call's sequence number keeps its ungrouped digits.
  const nextSequence = String(call.nextSequence);
  const sequencePart = call.closed
    ? format(t({ ctx: 'voice call' })`closed`)
    : format(
        t({
          comment: 'Voice call detail; nextSequence: number of the next audio chunk',
        })`next chunk ${nextSequence}`,
      );
  // The terminal reason is the server's text and stays as it is.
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
    ? (selected?.reason ?? format(t`Selected voice backend is unavailable`))
    : null;

  return {
    selectedBackendId: selected?.id ?? null,
    selectedBackendLabel: selected?.label ?? format(t`No voice backend`),
    degraded,
    degradedReason,
    options: backends.map(backend => ({
      ...backend,
      selected: selected?.id === backend.id,
      statusLabel: availabilityLabel(backend.availability),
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
        ? format(t`Selected TTS engine has no configured voices`)
        : format(t`Selected TTS engine is unavailable`)))
    : null;

  return {
    selectedEngineId: selectedEngine?.id ?? null,
    selectedEngineLabel: selectedEngine?.label ?? format(t`No TTS engine`),
    selectedVoiceId: selectedVoice?.id ?? null,
    selectedVoiceLabel: selectedVoice?.label ?? format(t`No voice`),
    degraded,
    degradedReason,
    engineOptions: engines.map(engine => ({
      ...engine,
      selected: engine.id === selectedEngine?.id,
      statusLabel: availabilityLabel(engine.availability),
    })),
    voiceOptions: (selectedEngine?.voices ?? []).map(voice => ({
      ...voice,
      selected: voice.id === selectedVoice?.id,
    })),
  };
}

/** The connection label of a persistent call: the same words as {@link getVoiceStatusLabel}. */
function getVoiceCallConnectionLabel(state: VoiceCallConnectionState): string {
  return getVoiceStatusLabel(state);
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

/** A permission prompt's label: one whole message per device and state. */
function permissionLabel(id: VoicePermissionPromptVM['id'], state: VoicePermissionState): string {
  if (id === 'microphone') {
    switch (state) {
      case 'granted':
        return format(t`Microphone granted`);
      case 'prompt':
        return format(t`Microphone needs permission`);
      case 'denied':
        return format(t`Microphone blocked`);
      case 'unavailable':
        return format(t`Microphone unavailable`);
      default:
        return format(t({ ctx: 'permission' })`Microphone`);
    }
  }
  switch (state) {
    case 'granted':
      return format(t`Screen context granted`);
    case 'prompt':
      return format(t`Screen context needs permission`);
    case 'denied':
      return format(t`Screen context blocked`);
    case 'unavailable':
      return format(t`Screen context unavailable`);
    default:
      return format(t({ ctx: 'permission' })`Screen context`);
  }
}

function permissionActionLabel(state: VoicePermissionState): string {
  switch (state) {
    case 'granted':
      return format(t({ ctx: 'permission state' })`Ready`);
    case 'prompt':
      return format(t({ ctx: 'permission action' })`Allow`);
    case 'denied':
      return format(t`Open browser settings`);
    case 'unavailable':
      return format(t({ ctx: 'permission state' })`Unavailable`);
    default:
      return format(t({ ctx: 'permission action' })`Check`);
  }
}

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
 * **Spec Reference**: specs/Public/Voice-Channel.md
 *
 * **Usage**:
 * ```typescript
 * getVoiceStatusIcon('listening');       // 'mic'
 * getVoiceStatusLabel('processing');     // 'Processing'
 * getVoiceStatusColor('speaking');       // 'info'
 * formatVoiceDuration(125);             // '2:05'
 * getSpeakerLabel('user');              // 'You'
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Status of a voice session.
 */
export type VoiceStatus = 'idle' | 'listening' | 'processing' | 'speaking';

/**
 * Speaker identity in a voice transcript.
 */
export type VoiceSpeaker = 'user' | 'agent';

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

// =============================================================================
// Constants
// =============================================================================

/** All valid voice statuses */
export const ALL_VOICE_STATUSES: readonly VoiceStatus[] = [
  'idle',
  'listening',
  'processing',
  'speaking',
] as const;

/** All valid speakers */
export const ALL_SPEAKERS: readonly VoiceSpeaker[] = ['user', 'agent'] as const;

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
      return 'mic-off';
    case 'listening':
      return 'mic';
    case 'processing':
      return 'loader';
    case 'speaking':
      return 'volume-2';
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
    case 'listening':
      return 'Listening';
    case 'processing':
      return 'Processing';
    case 'speaking':
      return 'Speaking';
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
      return 'muted';
    case 'listening':
      return 'success';
    case 'processing':
      return 'warning';
    case 'speaking':
      return 'info';
    default:
      return 'muted';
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

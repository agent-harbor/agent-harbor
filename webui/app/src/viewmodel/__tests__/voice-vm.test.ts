/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Voice Channel ViewModel Tests
 *
 * Comprehensive test suite for voice ViewModel functions:
 * - getVoiceStatusIcon: icon mapping for voice statuses
 * - getVoiceStatusLabel: label mapping for voice statuses
 * - getVoiceStatusColor: color mapping for voice statuses
 * - formatVoiceDuration: duration formatting
 * - getSpeakerLabel: speaker label mapping
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getVoiceStatusIcon,
  getVoiceStatusLabel,
  getVoiceStatusColor,
  formatVoiceDuration,
  getSpeakerLabel,
  ALL_VOICE_STATUSES,
  ALL_SPEAKERS,
} from '../voice-vm';
import { buildVoiceBackendSelectionVM } from '../../../../shared/src/viewmodel/voice-vm';

// =============================================================================
// getVoiceStatusIcon
// =============================================================================

describe('getVoiceStatusIcon', () => {
  it('returns mic-off for idle', () => {
    expect(getVoiceStatusIcon('idle')).toBe('mic-off');
  });

  it('returns mic for listening', () => {
    expect(getVoiceStatusIcon('listening')).toBe('mic');
  });

  it('returns loader for processing', () => {
    expect(getVoiceStatusIcon('processing')).toBe('loader');
  });

  it('returns volume-2 for speaking', () => {
    expect(getVoiceStatusIcon('speaking')).toBe('volume-2');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_VOICE_STATUSES) {
      expect(getVoiceStatusIcon(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// getVoiceStatusLabel
// =============================================================================

describe('getVoiceStatusLabel', () => {
  it('returns Idle for idle', () => {
    expect(getVoiceStatusLabel('idle')).toBe('Idle');
  });

  it('returns Listening for listening', () => {
    expect(getVoiceStatusLabel('listening')).toBe('Listening');
  });

  it('returns Processing for processing', () => {
    expect(getVoiceStatusLabel('processing')).toBe('Processing');
  });

  it('returns Speaking for speaking', () => {
    expect(getVoiceStatusLabel('speaking')).toBe('Speaking');
  });

  it('returns a non-empty value for all statuses', () => {
    for (const status of ALL_VOICE_STATUSES) {
      expect(getVoiceStatusLabel(status).length).toBeGreaterThan(0);
    }
  });
});

// =============================================================================
// getVoiceStatusColor
// =============================================================================

describe('getVoiceStatusColor', () => {
  it('returns muted for idle', () => {
    expect(getVoiceStatusColor('idle')).toBe('muted');
  });

  it('returns success for listening', () => {
    expect(getVoiceStatusColor('listening')).toBe('success');
  });

  it('returns warning for processing', () => {
    expect(getVoiceStatusColor('processing')).toBe('warning');
  });

  it('returns info for speaking', () => {
    expect(getVoiceStatusColor('speaking')).toBe('info');
  });

  it('returns a value for all valid statuses', () => {
    for (const status of ALL_VOICE_STATUSES) {
      expect(getVoiceStatusColor(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// formatVoiceDuration
// =============================================================================

describe('formatVoiceDuration', () => {
  it('formats zero seconds', () => {
    expect(formatVoiceDuration(0)).toBe('0:00');
  });

  it('formats seconds under a minute', () => {
    expect(formatVoiceDuration(45)).toBe('0:45');
  });

  it('formats exactly one minute', () => {
    expect(formatVoiceDuration(60)).toBe('1:00');
  });

  it('formats minutes and seconds', () => {
    expect(formatVoiceDuration(125)).toBe('2:05');
  });

  it('formats with hours', () => {
    expect(formatVoiceDuration(3661)).toBe('1:01:01');
  });

  it('pads minutes with leading zero when hours present', () => {
    expect(formatVoiceDuration(3605)).toBe('1:00:05');
  });

  it('handles negative values gracefully', () => {
    expect(formatVoiceDuration(-5)).toBe('0:00');
  });

  it('floors fractional seconds', () => {
    expect(formatVoiceDuration(61.9)).toBe('1:01');
  });
});

// =============================================================================
// getSpeakerLabel
// =============================================================================

describe('getSpeakerLabel', () => {
  it('returns You for user', () => {
    expect(getSpeakerLabel('user')).toBe('You');
  });

  it('returns Agent for agent', () => {
    expect(getSpeakerLabel('agent')).toBe('Agent');
  });

  it('returns a non-empty value for all speakers', () => {
    for (const speaker of ALL_SPEAKERS) {
      expect(getSpeakerLabel(speaker).length).toBeGreaterThan(0);
    }
  });
});

// =============================================================================
// buildVoiceBackendSelectionVM
// =============================================================================

describe('buildVoiceBackendSelectionVM', () => {
  it('exposes available selected backend without degraded state', () => {
    const vm = buildVoiceBackendSelectionVM(
      [
        {
          id: 'fixture-asr',
          label: 'Fixture ASR',
          availability: 'available',
          requiresModel: false,
        },
        {
          id: 'whisper-local',
          label: 'Whisper Local',
          availability: 'unavailable',
          reason: 'model missing',
          requiresModel: true,
        },
      ],
      'fixture-asr',
    );

    expect(vm.selectedBackendId).toBe('fixture-asr');
    expect(vm.degraded).toBe(false);
    expect(vm.options.find(option => option.id === 'fixture-asr')?.selected).toBe(true);
  });

  it('keeps unavailable selected backend visible as degraded', () => {
    const vm = buildVoiceBackendSelectionVM(
      [
        {
          id: 'whisper-local',
          label: 'Whisper Local',
          availability: 'unavailable',
          reason: 'ggml-tiny.bin missing',
          requiresModel: true,
        },
      ],
      'whisper-local',
    );

    expect(vm.selectedBackendId).toBe('whisper-local');
    expect(vm.degraded).toBe(true);
    expect(vm.degradedReason).toBe('ggml-tiny.bin missing');
    expect(vm.options[0]?.statusLabel).toBe('unavailable');
  });

  it('falls back to the first available backend when selection is absent', () => {
    const vm = buildVoiceBackendSelectionVM(
      [
        {
          id: 'whisper-local',
          label: 'Whisper Local',
          availability: 'unavailable',
          reason: 'model missing',
          requiresModel: true,
        },
        {
          id: 'fixture-asr',
          label: 'Fixture ASR',
          availability: 'available',
          requiresModel: false,
        },
      ],
      'missing-backend',
    );

    expect(vm.selectedBackendId).toBe('fixture-asr');
    expect(vm.degraded).toBe(false);
  });
});

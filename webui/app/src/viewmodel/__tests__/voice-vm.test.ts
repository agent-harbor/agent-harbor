/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Voice Channel ViewModel Tests
 */

import { describe, it, expect } from 'vitest';
import {
  ALL_SPEAKERS,
  ALL_VOICE_AUDIO_MODES,
  ALL_VOICE_CALL_CONNECTION_STATES,
  ALL_VOICE_SCREEN_CONTEXT_MODES,
  ALL_VOICE_STATUSES,
  buildVoiceBackendSelectionVM,
  buildVoiceCallStateVM,
  buildVoiceLeaderPhraseVM,
  buildVoicePermissionPrompts,
  buildVoiceTtsSelectionVM,
  formatVoiceDuration,
  getSpeakerLabel,
  getVoiceAudioModeDescription,
  getVoiceAudioModeLabel,
  getVoiceScreenContextModeLabel,
  getVoiceStatusColor,
  getVoiceStatusIcon,
  getVoiceStatusLabel,
  normalizeVoiceCallConnectionState,
} from '@agent-harbor/webui-shared/viewmodel/voice-vm';

describe('voice status helpers', () => {
  it('uses the VMC5 persistent-call state vocabulary', () => {
    expect(ALL_VOICE_CALL_CONNECTION_STATES).toEqual([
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
    ]);
    expect(ALL_VOICE_STATUSES).toBe(ALL_VOICE_CALL_CONNECTION_STATES);
  });

  it('returns icons for every call state', () => {
    expect(getVoiceStatusIcon('idle')).toBe('mic-off');
    expect(getVoiceStatusIcon('connecting')).toBe('loader');
    expect(getVoiceStatusIcon('listening')).toBe('mic');
    expect(getVoiceStatusIcon('user-speaking')).toBe('mic');
    expect(getVoiceStatusIcon('thinking')).toBe('loader');
    expect(getVoiceStatusIcon('assistant-speaking')).toBe('volume-2');
    expect(getVoiceStatusIcon('interrupted')).toBe('pause-circle');
    expect(getVoiceStatusIcon('reconnecting')).toBe('loader');
    expect(getVoiceStatusIcon('ended')).toBe('mic-off');
    expect(getVoiceStatusIcon('error')).toBe('alert-triangle');
  });

  it('returns labels for every call state', () => {
    expect(getVoiceStatusLabel('idle')).toBe('Idle');
    expect(getVoiceStatusLabel('connecting')).toBe('Connecting');
    expect(getVoiceStatusLabel('listening')).toBe('Listening');
    expect(getVoiceStatusLabel('user-speaking')).toBe('User speaking');
    expect(getVoiceStatusLabel('thinking')).toBe('Thinking');
    expect(getVoiceStatusLabel('assistant-speaking')).toBe('Assistant speaking');
    expect(getVoiceStatusLabel('interrupted')).toBe('Interrupted');
    expect(getVoiceStatusLabel('reconnecting')).toBe('Reconnecting');
    expect(getVoiceStatusLabel('ended')).toBe('Ended');
    expect(getVoiceStatusLabel('error')).toBe('Error');
  });

  it('returns semantic colors for every call state', () => {
    expect(getVoiceStatusColor('idle')).toBe('muted');
    expect(getVoiceStatusColor('connecting')).toBe('warning');
    expect(getVoiceStatusColor('listening')).toBe('success');
    expect(getVoiceStatusColor('user-speaking')).toBe('success');
    expect(getVoiceStatusColor('thinking')).toBe('warning');
    expect(getVoiceStatusColor('assistant-speaking')).toBe('info');
    expect(getVoiceStatusColor('interrupted')).toBe('info');
    expect(getVoiceStatusColor('reconnecting')).toBe('warning');
    expect(getVoiceStatusColor('ended')).toBe('muted');
    expect(getVoiceStatusColor('error')).toBe('error');
  });

  it('maps legacy statuses only when a boundary still receives them', () => {
    expect(normalizeVoiceCallConnectionState('idle')).toBe('idle');
    expect(normalizeVoiceCallConnectionState('listening')).toBe('listening');
    expect(normalizeVoiceCallConnectionState('processing')).toBe('thinking');
    expect(normalizeVoiceCallConnectionState('speaking')).toBe('assistant-speaking');
  });
});

describe('formatVoiceDuration', () => {
  it('formats common durations', () => {
    expect(formatVoiceDuration(0)).toBe('0:00');
    expect(formatVoiceDuration(45)).toBe('0:45');
    expect(formatVoiceDuration(60)).toBe('1:00');
    expect(formatVoiceDuration(125)).toBe('2:05');
    expect(formatVoiceDuration(3661)).toBe('1:01:01');
    expect(formatVoiceDuration(3605)).toBe('1:00:05');
  });

  it('handles edge values', () => {
    expect(formatVoiceDuration(-5)).toBe('0:00');
    expect(formatVoiceDuration(61.9)).toBe('1:01');
  });
});

describe('getSpeakerLabel', () => {
  it('labels every speaker', () => {
    expect(getSpeakerLabel('user')).toBe('You');
    expect(getSpeakerLabel('agent')).toBe('Agent');

    for (const speaker of ALL_SPEAKERS) {
      expect(getSpeakerLabel(speaker).length).toBeGreaterThan(0);
    }
  });
});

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

describe('VMC5 voice surface state', () => {
  it('labels every WebUI audio mode and screen-context mode', () => {
    expect(ALL_VOICE_SCREEN_CONTEXT_MODES).toEqual([
      'off',
      'metadata',
      'screenshot-ocr',
      'vision-summary',
    ]);

    for (const mode of ALL_VOICE_AUDIO_MODES) {
      expect(getVoiceAudioModeLabel(mode).length).toBeGreaterThan(0);
      expect(getVoiceAudioModeDescription(mode).length).toBeGreaterThan(0);
    }

    for (const mode of ALL_VOICE_SCREEN_CONTEXT_MODES) {
      expect(getVoiceScreenContextModeLabel(mode).length).toBeGreaterThan(0);
    }
  });

  it('builds explicit permission prompts without hiding denied or unavailable states', () => {
    const prompts = buildVoicePermissionPrompts('denied', 'unavailable');

    expect(prompts).toEqual([
      {
        id: 'microphone',
        label: 'Microphone blocked',
        state: 'denied',
        actionLabel: 'Open browser settings',
        blocked: true,
      },
      {
        id: 'screen-context',
        label: 'Screen context unavailable',
        state: 'unavailable',
        actionLabel: 'Unavailable',
        blocked: true,
      },
    ]);
  });

  it('builds leader/wake phrase state for always-on mode', () => {
    expect(buildVoiceLeaderPhraseVM()).toEqual({
      leaderPhrase: 'Harbor',
      wakePhrase: 'please',
      phrase: 'Harbor, please',
      valid: true,
      validationMessage: null,
    });

    expect(
      buildVoiceLeaderPhraseVM({
        leaderPhrase: '  Artemis ',
        wakePhrase: ' now ',
      }),
    ).toMatchObject({
      leaderPhrase: 'Artemis',
      wakePhrase: 'now',
      phrase: 'Artemis, now',
      valid: true,
    });

    expect(buildVoiceLeaderPhraseVM({ leaderPhrase: '', wakePhrase: 'please' })).toMatchObject({
      valid: false,
      validationMessage: 'Leader and wake phrases are required',
    });
  });

  it('builds call-state transitions with interruption and hang-up affordances', () => {
    const speaking = buildVoiceCallStateVM({
      callId: 'call-1',
      connectionState: 'assistant-speaking',
      sourceLabel: 'WebUI task details',
      nextSequence: 7,
      completedTurns: 3,
      closed: false,
    });

    expect(speaking.label).toBe('Assistant speaking');
    expect(speaking.tone).toBe('info');
    expect(speaking.detail).toContain('Call call-1');
    expect(speaking.detail).toContain('3 turns');
    expect(speaking.detail).toContain('next chunk 7');
    expect(speaking.canInterrupt).toBe(true);
    expect(speaking.canHangUp).toBe(true);

    const reconnecting = buildVoiceCallStateVM({
      callId: 'call-1',
      connectionState: 'reconnecting',
      sourceLabel: 'WebUI task details',
      nextSequence: 8,
      completedTurns: 3,
      closed: false,
    });

    expect(reconnecting.label).toBe('Reconnecting');
    expect(reconnecting.tone).toBe('warning');
    expect(reconnecting.canInterrupt).toBe(false);
    expect(reconnecting.canHangUp).toBe(true);

    const ended = buildVoiceCallStateVM({
      callId: 'call-1',
      connectionState: 'ended',
      sourceLabel: 'WebUI task details',
      nextSequence: 8,
      completedTurns: 4,
      closed: true,
      terminalReason: 'user hang-up',
    });

    expect(ended.label).toBe('Ended');
    expect(ended.tone).toBe('muted');
    expect(ended.detail).toContain('closed; user hang-up');
    expect(ended.canInterrupt).toBe(false);
    expect(ended.canHangUp).toBe(false);
  });

  it('selects TTS engine and voice while preserving degraded engines', () => {
    const selection = buildVoiceTtsSelectionVM(
      [
        {
          id: 'piper',
          label: 'Piper',
          availability: 'available',
          voices: [
            { id: 'lessac', label: 'Lessac' },
            { id: 'amy', label: 'Amy' },
          ],
        },
        {
          id: 'kokoro',
          label: 'Kokoro',
          availability: 'unavailable',
          reason: 'model not provisioned',
          voices: [{ id: 'af-heart', label: 'AF Heart' }],
        },
      ],
      'kokoro',
      'af-heart',
    );

    expect(selection.selectedEngineId).toBe('kokoro');
    expect(selection.selectedVoiceId).toBe('af-heart');
    expect(selection.degraded).toBe(true);
    expect(selection.degradedReason).toBe('model not provisioned');
    expect(selection.engineOptions.find(engine => engine.id === 'kokoro')?.selected).toBe(true);
    expect(selection.voiceOptions).toEqual([
      {
        id: 'af-heart',
        label: 'AF Heart',
        selected: true,
      },
    ]);
  });
});

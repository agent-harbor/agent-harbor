/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const getUserPreferences = vi.hoisted(() => vi.fn());
const updateUserPreferences = vi.hoisted(() => vi.fn());
const getVoiceTtsBackends = vi.hoisted(() => vi.fn());
const startVoiceCall = vi.hoisted(() => vi.fn());
const finalizeVoiceCall = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    getUserPreferences,
    updateUserPreferences,
    getVoiceTtsBackends,
    startVoiceCall,
    finalizeVoiceCall,
  },
}));

import Settings from '../settings';

describe('Settings voice surface', () => {
  beforeEach(() => {
    getUserPreferences.mockResolvedValue({});
    updateUserPreferences.mockResolvedValue({});
    startVoiceCall.mockResolvedValue({
      callId: 'call-webui-settings',
      source: 'webRtcBridge',
      nextSequence: 0,
      completedTurns: 0,
      closed: false,
      terminalReason: null,
      idleTimeoutMs: 30000,
      maxDurationMs: 600000,
      maxAudioBytes: 10485760,
    });
    finalizeVoiceCall.mockResolvedValue({
      callId: 'call-webui-settings',
      closed: true,
      nextSequence: 0,
      completedTurns: 0,
      terminalReason: 'clientClosed',
      events: [{ type: 'ended', reason: 'clientClosed', completedTurns: 0 }],
    });
    getVoiceTtsBackends.mockResolvedValue({
      configSource: 'env:AH_VOICE_REST_CONFIG',
      defaultTtsEngineId: 'fixture-tts',
      engines: [
        {
          id: 'fixture-tts',
          label: 'Configured Fixture',
          availability: 'available',
          requiresModel: false,
          deterministic: true,
          voices: [
            { id: 'fixture-voice', label: 'Configured Fixture Voice', availability: 'available' },
          ],
        },
        {
          id: 'system-tts',
          label: 'Configured System',
          availability: 'unavailable',
          reason: 'system TTS command not found',
          requiresModel: false,
          deterministic: false,
          voices: [
            {
              id: 'system-default',
              label: 'System Default',
              availability: 'unavailable',
              reason: 'system TTS command not found',
            },
          ],
        },
        {
          id: 'piper',
          label: 'Configured Piper',
          availability: 'unavailable',
          reason: 'piper model path is not configured',
          requiresModel: true,
          deterministic: true,
          voices: [
            {
              id: 'piper-model',
              label: 'Configured Piper Model',
              availability: 'unavailable',
              reason: 'piper model path is not configured',
            },
          ],
        },
      ],
    });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('loads saved voice preferences and persists user changes through the preferences API', async () => {
    getUserPreferences.mockResolvedValue({
      voice_preferences: {
        audio_mode: 'always-on',
        tts_engine_id: 'system-tts',
        tts_voice_id: 'system-default',
        leader_phrase: 'Artemis',
        wake_phrase: 'now',
        screen_context_mode: 'metadata',
        always_on_enabled: true,
      },
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    expect(screen.getByTestId('voice-settings-tab')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByRole('option', { name: 'Configured Fixture (available)' })).toBeTruthy();
    });
    await waitFor(() => {
      expect(screen.getByRole('option', { name: 'Configured Piper (unavailable)' })).toBeTruthy();
    });
    await waitFor(() => {
      expect(screen.getByTestId('tts-engine-select')).toHaveValue('system-tts');
    });

    expect(screen.getByTestId('audio-mode-always-on')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('leader-phrase-input')).toHaveValue('Artemis');
    expect(screen.getByTestId('wake-phrase-input')).toHaveValue('now');
    expect(screen.getByTestId('screen-context-metadata')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('system-default');
    expect(updateUserPreferences).not.toHaveBeenCalled();

    await fireEvent.input(screen.getByTestId('leader-phrase-input'), {
      target: { value: 'Atlas' },
    });
    await fireEvent.input(screen.getByTestId('wake-phrase-input'), {
      target: { value: 'go' },
    });
    expect(screen.getByTestId('leader-phrase-input')).toHaveValue('Atlas');
    expect(screen.getByTestId('wake-phrase-input')).toHaveValue('go');

    await fireEvent.click(screen.getByTestId('audio-mode-hold-to-talk'));
    expect(screen.getByTestId('audio-mode-hold-to-talk')).toHaveAttribute('aria-pressed', 'true');
    await waitFor(() => {
      expect(updateUserPreferences).toHaveBeenCalledWith(
        expect.objectContaining({
          voice_preferences: expect.objectContaining({
            audio_mode: 'hold-to-talk',
            always_on_enabled: false,
          }),
        }),
      );
    });

    await fireEvent.click(screen.getByTestId('screen-context-vision-summary'));
    expect(screen.getByTestId('screen-context-vision-summary')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByTestId('permission-screen-context').textContent).toContain(
      'Screen context granted',
    );
    expect(updateUserPreferences).toHaveBeenCalledWith(
      expect.objectContaining({
        voice_preferences: expect.objectContaining({
          screen_context_mode: 'vision-summary',
        }),
      }),
    );

    await fireEvent.change(screen.getByTestId('tts-engine-select'), {
      target: { value: 'piper' },
    });
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('piper-model');
    expect(screen.getByTestId('tts-degraded').textContent).toContain(
      'piper model path is not configured',
    );
    expect(updateUserPreferences).toHaveBeenCalledWith(
      expect.objectContaining({
        voice_preferences: expect.objectContaining({
          tts_engine_id: 'piper',
          tts_voice_id: 'piper-model',
        }),
      }),
    );
    expect(updateUserPreferences).toHaveBeenCalledWith(
      expect.objectContaining({
        voice_preferences: expect.objectContaining({
          leader_phrase: 'Atlas',
        }),
      }),
    );
    expect(updateUserPreferences).toHaveBeenCalledWith(
      expect.objectContaining({
        voice_preferences: expect.objectContaining({
          wake_phrase: 'go',
        }),
      }),
    );
  });

  it('falls back for invalid saved TTS selections without persisting normalization', async () => {
    getUserPreferences.mockResolvedValue({
      voice_preferences: {
        tts_engine_id: 'missing-engine',
        tts_voice_id: 'missing-voice',
      },
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('tts-engine-select')).toHaveValue('fixture-tts');
    });
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('fixture-voice');
    expect(updateUserPreferences).not.toHaveBeenCalled();
  });

  it('starts and stops a WebUI push/hold voice call with persisted preferences', async () => {
    getUserPreferences.mockResolvedValue({
      voice_preferences: {
        audio_mode: 'hold-to-talk',
        tts_engine_id: 'fixture-tts',
        tts_voice_id: 'fixture-voice',
        leader_phrase: 'Harbor',
        wake_phrase: 'please',
        screen_context_mode: 'metadata',
        always_on_enabled: false,
      },
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('audio-mode-hold-to-talk')).toHaveAttribute('aria-pressed', 'true');
    });
    await fireEvent.click(screen.getByTestId('start-audio-button'));

    await waitFor(() => {
      expect(startVoiceCall).toHaveBeenCalledWith(
        expect.objectContaining({
          source: 'webRtcBridge',
          ttsVoice: 'fixture-voice',
          leader: 'Harbor',
          leaderSuffix: 'please',
          requireLeaderOnFirstTurn: false,
          webUi: { route: '/settings' },
          sourceContext: expect.arrayContaining([
            expect.objectContaining({
              key: 'webui.route',
              source: 'webUi',
              resourceUri: 'ah://webui/settings',
            }),
            expect.objectContaining({
              key: 'webui.audioMode',
              source: 'webUi',
              summary: 'hold-to-talk',
            }),
          ]),
        }),
      );
    });
    expect(screen.getByTestId('voice-call-state').textContent).toContain('call-webui-settings');
    expect(screen.getByTestId('permission-microphone').textContent).toContain(
      'Microphone needs permission',
    );

    await fireEvent.click(screen.getByTestId('stop-audio-button'));
    await waitFor(() => {
      expect(finalizeVoiceCall).toHaveBeenCalledWith('call-webui-settings');
    });
  });

  it('starts an always-on voice call with leader enforcement and saved TTS voice', async () => {
    startVoiceCall.mockResolvedValue({
      callId: 'call-always-on-settings',
      source: 'alwaysOn',
      nextSequence: 0,
      completedTurns: 0,
      closed: false,
      terminalReason: null,
      idleTimeoutMs: 30000,
      maxDurationMs: 600000,
      maxAudioBytes: 10485760,
    });
    getUserPreferences.mockResolvedValue({
      voice_preferences: {
        audio_mode: 'always-on',
        tts_engine_id: 'fixture-tts',
        tts_voice_id: 'fixture-voice',
        leader_phrase: 'Artemis',
        wake_phrase: 'now',
        screen_context_mode: 'off',
        always_on_enabled: true,
      },
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('audio-mode-always-on')).toHaveAttribute('aria-pressed', 'true');
    });
    await fireEvent.click(screen.getByTestId('start-audio-button'));

    await waitFor(() => {
      expect(startVoiceCall).toHaveBeenCalledWith(
        expect.objectContaining({
          source: 'alwaysOn',
          ttsVoice: 'fixture-voice',
          leader: 'Artemis',
          leaderSuffix: 'now',
          requireLeaderOnFirstTurn: true,
          webUi: { route: '/settings' },
        }),
      );
    });
    expect(screen.getByTestId('voice-call-state').textContent).toContain('alwaysOn');
  });
});

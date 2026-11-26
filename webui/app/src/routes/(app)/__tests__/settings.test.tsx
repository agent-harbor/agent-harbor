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
const previewVoiceTts = vi.hoisted(() => vi.fn());
const startVoiceCall = vi.hoisted(() => vi.fn());
const pushVoiceCallChunk = vi.hoisted(() => vi.fn());
const finalizeVoiceCall = vi.hoisted(() => vi.fn());
const startBrowserVoiceCapture = vi.hoisted(() => vi.fn());
const playAssistantAudio = vi.hoisted(() => vi.fn());
const playPreviewAudio = vi.hoisted(() => vi.fn());
const stopAssistantAudioPlayback = vi.hoisted(() => vi.fn());
const disposeAssistantAudioPlayback = vi.hoisted(() => vi.fn());

interface MockCaptureChunk {
  audioBase64: string;
  contentType: 'audio/wav';
  sampleRateHz: number;
  sampleCount: number;
}

interface MockCaptureOptions {
  onChunk: (chunk: MockCaptureChunk) => void;
  onCaptureState?: (state: 'listening' | 'user-speaking') => void;
}

let latestCaptureOptions: MockCaptureOptions | null = null;
let stopCapture: ReturnType<typeof vi.fn>;

vi.mock('~/lib/api', () => ({
  // The Telemetry and Public Badge tabs' clients (live services); unused here.
  telemetryHealthClient: {},
  telemetryBadgeClient: {},
  apiClient: {
    getUserPreferences,
    updateUserPreferences,
    getVoiceTtsBackends,
    previewVoiceTts,
    startVoiceCall,
    pushVoiceCallChunk,
    finalizeVoiceCall,
  },
}));

vi.mock('~/lib/voice/audio-capture', () => ({
  WAV_CONTENT_TYPE: 'audio/wav',
  VoiceCaptureUnavailableError: class VoiceCaptureUnavailableError extends Error {},
  startBrowserVoiceCapture,
}));

vi.mock('~/lib/voice/assistant-audio-playback', () => ({
  createAssistantAudioPlayback: () => ({
    play: playAssistantAudio,
    playAudio: playPreviewAudio,
    stop: stopAssistantAudioPlayback,
    dispose: disposeAssistantAudioPlayback,
  }),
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
    playAssistantAudio.mockResolvedValue(true);
    playPreviewAudio.mockResolvedValue(true);
    previewVoiceTts.mockResolvedValue({
      audioBase64: 'UklGRlBSRVZJRVc=',
      contentType: 'audio/wav',
      backendId: 'fixture-tts',
      voiceId: 'fixture-voice',
      audioBytes: 88,
      sampleRateHz: 16000,
      durationMs: 250,
      audioBlake3: 'preview-hash',
      text: 'Agent Harbor voice preview is ready.',
      adapted: true,
    });
    pushVoiceCallChunk.mockImplementation(
      (
        callId: string,
        request: {
          sequence?: number;
          last?: boolean;
          audioBase64: string;
          contentType?: string;
        },
      ) =>
        Promise.resolve({
          callId,
          accepted: true,
          last: request.last ?? false,
          nextSequence: (request.sequence ?? 0) + 1,
          audioBytes: 44,
          audioBlake3: 'chunk-hash',
          closed: false,
          events: [],
        }),
    );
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
    latestCaptureOptions = null;
    stopCapture = vi.fn().mockResolvedValue(null);
    startBrowserVoiceCapture.mockImplementation((options: MockCaptureOptions) => {
      latestCaptureOptions = options;
      return Promise.resolve({ stop: stopCapture });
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

  it('previews the selected TTS engine and voice without starting a manager call', async () => {
    getUserPreferences.mockResolvedValue({
      voice_preferences: {
        tts_engine_id: 'fixture-tts',
        tts_voice_id: 'fixture-voice',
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
    await fireEvent.click(screen.getByTestId('tts-preview-button'));

    await waitFor(() => {
      expect(previewVoiceTts).toHaveBeenCalledWith({
        backendId: 'fixture-tts',
        voiceId: 'fixture-voice',
      });
    });
    await waitFor(() => {
      expect(playPreviewAudio).toHaveBeenCalledWith(
        expect.objectContaining({
          audioBase64: 'UklGRlBSRVZJRVc=',
          contentType: 'audio/wav',
        }),
      );
    });
    expect(startVoiceCall).not.toHaveBeenCalled();
    expect(startBrowserVoiceCapture).not.toHaveBeenCalled();
    expect(finalizeVoiceCall).not.toHaveBeenCalled();
    expect(playAssistantAudio).not.toHaveBeenCalled();
  });

  it('shows TTS preview API and playback failures without starting or finalizing calls', async () => {
    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await waitFor(() => {
      expect(screen.getByTestId('tts-engine-select')).toHaveValue('fixture-tts');
    });
    previewVoiceTts.mockRejectedValueOnce(new Error('preview failed'));

    await fireEvent.click(screen.getByTestId('tts-preview-button'));

    await waitFor(() => {
      expect(screen.getByTestId('tts-preview-error').textContent).toContain('Preview failed');
    });
    expect(playPreviewAudio).not.toHaveBeenCalled();

    previewVoiceTts.mockResolvedValueOnce({
      audioBase64: 'UklGRlBSRVZJRVc=',
      contentType: 'audio/wav',
      backendId: 'fixture-tts',
      voiceId: 'fixture-voice',
      audioBytes: 88,
      sampleRateHz: 16000,
      durationMs: 250,
      audioBlake3: 'preview-hash',
      text: 'Agent Harbor voice preview is ready.',
      adapted: true,
    });
    playPreviewAudio.mockResolvedValueOnce(false);

    await fireEvent.click(screen.getByTestId('tts-preview-button'));

    await waitFor(() => {
      expect(screen.getByTestId('tts-preview-error').textContent).toContain(
        'Preview playback is unavailable',
      );
    });
    expect(startVoiceCall).not.toHaveBeenCalled();
    expect(startBrowserVoiceCapture).not.toHaveBeenCalled();
    expect(finalizeVoiceCall).not.toHaveBeenCalled();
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
    expect(startBrowserVoiceCapture).not.toHaveBeenCalled();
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
            expect.objectContaining({
              key: 'webui.audioTransport',
              source: 'webUi',
              summary: 'rest-wav-chunks',
            }),
          ]),
        }),
      );
    });
    expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('voice-call-state').textContent).toContain('call-webui-settings');
    expect(screen.getByTestId('permission-microphone').textContent).toContain('Microphone granted');

    await fireEvent.click(screen.getByTestId('stop-audio-button'));
    expect(stopAssistantAudioPlayback).toHaveBeenCalledTimes(1);
    await waitFor(() => {
      expect(finalizeVoiceCall).toHaveBeenCalledWith('call-webui-settings');
    });
    expect(stopCapture).toHaveBeenCalledTimes(1);
  });

  it('streams microphone WAV chunks with incrementing REST sequences and appends server events', async () => {
    pushVoiceCallChunk.mockImplementation(
      (
        callId: string,
        request: {
          sequence?: number;
          last?: boolean;
          audioBase64: string;
          contentType?: string;
        },
      ) =>
        Promise.resolve({
          callId,
          accepted: true,
          last: request.last ?? false,
          nextSequence: (request.sequence ?? 0) + 1,
          audioBytes: 44,
          audioBlake3: `chunk-${request.sequence ?? 0}`,
          closed: false,
          events:
            request.sequence === 0
              ? [
                  {
                    type: 'userTurn',
                    turnIndex: 0,
                    source: 'webRtcBridge',
                    transcript: 'show the current task',
                    correctedTranscript: 'show the current task',
                    commandText: 'show the current task',
                    audioBytes: 44,
                    audioBlake3: 'user-hash',
                    sampleRateHz: 16000,
                    userRequestedEnd: false,
                    artifactIds: [],
                  },
                  {
                    type: 'assistantAudio',
                    turnIndex: 0,
                    text: 'Current task summary is ready.',
                    audioBase64: 'UklGRg==',
                    contentType: 'audio/wav',
                    audioBytes: 128,
                    audioBlake3: 'assistant-hash',
                    sampleRateHz: 16000,
                    durationMs: 300,
                    artifactIds: ['voice-artifact-1'],
                  },
                ]
              : [],
        }),
    );

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    await waitFor(() => {
      expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    });

    latestCaptureOptions?.onCaptureState?.('user-speaking');
    latestCaptureOptions?.onChunk({
      audioBase64: 'UklGRiQAAAA=',
      contentType: 'audio/wav',
      sampleRateHz: 16000,
      sampleCount: 16000,
    });
    latestCaptureOptions?.onChunk({
      audioBase64: 'UklGRjAAAAA=',
      contentType: 'audio/wav',
      sampleRateHz: 16000,
      sampleCount: 16000,
    });

    await waitFor(() => {
      expect(pushVoiceCallChunk).toHaveBeenCalledTimes(2);
    });
    expect(pushVoiceCallChunk).toHaveBeenNthCalledWith(1, 'call-webui-settings', {
      audioBase64: 'UklGRiQAAAA=',
      contentType: 'audio/wav',
      sequence: 0,
      last: false,
    });
    expect(pushVoiceCallChunk).toHaveBeenNthCalledWith(2, 'call-webui-settings', {
      audioBase64: 'UklGRjAAAAA=',
      contentType: 'audio/wav',
      sequence: 1,
      last: false,
    });
    await waitFor(() => {
      expect(screen.getByTestId('transcript-history').textContent).toContain(
        'show the current task',
      );
    });
    expect(screen.getByTestId('transcript-history').textContent).toContain(
      'Current task summary is ready.',
    );
    expect(playAssistantAudio).toHaveBeenCalledWith(
      expect.objectContaining({
        type: 'assistantAudio',
        audioBase64: 'UklGRg==',
        contentType: 'audio/wav',
      }),
    );
    expect(screen.getByTestId('voice-call-state').textContent).toContain('next chunk 2');
  });

  it('plays assistant audio returned by finalize responses', async () => {
    finalizeVoiceCall.mockResolvedValue({
      callId: 'call-webui-settings',
      closed: true,
      nextSequence: 0,
      completedTurns: 1,
      terminalReason: 'clientClosed',
      events: [
        {
          type: 'assistantAudio',
          turnIndex: 1,
          text: 'Call closed.',
          audioBase64: 'UklGRkZJTkFM',
          contentType: 'audio/wav',
          audioBytes: 96,
          audioBlake3: 'final-assistant-hash',
          sampleRateHz: 16000,
          durationMs: 200,
          artifactIds: [],
        },
        { type: 'ended', reason: 'clientClosed', completedTurns: 1 },
      ],
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    await waitFor(() => {
      expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    });
    expect(playAssistantAudio).not.toHaveBeenCalled();

    await fireEvent.click(screen.getByTestId('stop-audio-button'));

    await waitFor(() => {
      expect(playAssistantAudio).toHaveBeenCalledWith(
        expect.objectContaining({
          audioBase64: 'UklGRkZJTkFM',
          contentType: 'audio/wav',
        }),
      );
    });
    expect(stopAssistantAudioPlayback).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('transcript-history').textContent).toContain('Call closed.');
  });

  it('interrupts assistant playback without stopping microphone capture or the call', async () => {
    pushVoiceCallChunk.mockResolvedValue({
      callId: 'call-webui-settings',
      accepted: true,
      last: false,
      nextSequence: 1,
      audioBytes: 44,
      audioBlake3: 'chunk-0',
      closed: false,
      events: [
        {
          type: 'assistantAudio',
          turnIndex: 0,
          text: 'Interruptible reply.',
          audioBase64: 'UklGRg==',
          contentType: 'audio/wav',
          audioBytes: 128,
          audioBlake3: 'assistant-hash',
          sampleRateHz: 16000,
          durationMs: 300,
          artifactIds: [],
        },
      ],
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    await waitFor(() => {
      expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    });
    latestCaptureOptions?.onChunk({
      audioBase64: 'UklGRiQAAAA=',
      contentType: 'audio/wav',
      sampleRateHz: 16000,
      sampleCount: 16000,
    });
    await waitFor(() => {
      expect(playAssistantAudio).toHaveBeenCalledTimes(1);
    });

    await fireEvent.click(screen.getByTestId('interrupt-playback-button'));

    expect(stopAssistantAudioPlayback).toHaveBeenCalledTimes(1);
    expect(stopCapture).not.toHaveBeenCalled();
    expect(finalizeVoiceCall).not.toHaveBeenCalled();
    expect(screen.getByTestId('voice-call-state').textContent).toContain('Interrupted');
  });

  it('keeps the call active when assistant audio playback rejects', async () => {
    playAssistantAudio.mockRejectedValue(new Error('autoplay blocked'));
    pushVoiceCallChunk.mockResolvedValue({
      callId: 'call-webui-settings',
      accepted: true,
      last: false,
      nextSequence: 1,
      audioBytes: 44,
      audioBlake3: 'chunk-0',
      closed: false,
      events: [
        {
          type: 'assistantAudio',
          turnIndex: 0,
          text: 'Playback may be blocked.',
          audioBase64: 'UklGRg==',
          contentType: 'audio/wav',
          audioBytes: 128,
          audioBlake3: 'assistant-hash',
          sampleRateHz: 16000,
          durationMs: 300,
          artifactIds: [],
        },
      ],
    });

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    await waitFor(() => {
      expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    });

    latestCaptureOptions?.onChunk({
      audioBase64: 'UklGRiQAAAA=',
      contentType: 'audio/wav',
      sampleRateHz: 16000,
      sampleCount: 16000,
    });

    await waitFor(() => {
      expect(playAssistantAudio).toHaveBeenCalledTimes(1);
    });
    expect(screen.getByTestId('voice-call-state').textContent).toContain('call-webui-settings');
    expect(screen.getByTestId('voice-call-state').textContent).not.toContain('Error');
  });

  it('finalizes the opened REST call and shows an error when microphone capture fails', async () => {
    startBrowserVoiceCapture.mockRejectedValue(new DOMException('denied', 'NotAllowedError'));

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));

    await waitFor(() => {
      expect(startVoiceCall).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(finalizeVoiceCall).toHaveBeenCalledWith('call-webui-settings');
    });
    await waitFor(() => {
      expect(screen.getByTestId('voice-call-state').textContent).toContain('Error');
    });
    expect(screen.getByTestId('voice-call-state').textContent).toContain(
      'microphone capture failed',
    );
    expect(screen.getByTestId('permission-microphone').textContent).toContain('Microphone blocked');
  });

  it('sends a final buffered WAV chunk and does not double-finalize when it closes the call', async () => {
    stopCapture.mockResolvedValue({
      audioBase64: 'UklGRkZJTkFM',
      contentType: 'audio/wav',
      sampleRateHz: 16000,
      sampleCount: 2400,
    });
    pushVoiceCallChunk.mockImplementation(
      (
        callId: string,
        request: {
          sequence?: number;
          last?: boolean;
          audioBase64: string;
          contentType?: string;
        },
      ) =>
        Promise.resolve({
          callId,
          accepted: true,
          last: request.last ?? false,
          nextSequence: (request.sequence ?? 0) + 1,
          audioBytes: 44,
          audioBlake3: 'final-chunk-hash',
          closed: true,
          events: [{ type: 'ended', reason: 'clientClosed', completedTurns: 0 }],
        }),
    );

    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    await waitFor(() => {
      expect(startBrowserVoiceCapture).toHaveBeenCalledTimes(1);
    });
    await fireEvent.click(screen.getByTestId('stop-audio-button'));

    await waitFor(() => {
      expect(stopCapture).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(pushVoiceCallChunk).toHaveBeenCalledWith('call-webui-settings', {
        audioBase64: 'UklGRkZJTkFM',
        contentType: 'audio/wav',
        sequence: 0,
        last: true,
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('voice-call-state').textContent).toContain('Ended');
    });
    expect(finalizeVoiceCall).not.toHaveBeenCalled();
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

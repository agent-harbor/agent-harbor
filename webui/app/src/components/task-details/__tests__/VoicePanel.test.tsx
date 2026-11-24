/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';

import { VoicePanel } from '@agent-harbor/webui-shared/components/task-details/VoicePanel';
import type {
  AssistantFinding,
  TranscriptSegment,
} from '@agent-harbor/webui-shared/components/task-details/VoicePanel';

const transcript: TranscriptSegment[] = [
  {
    speaker: 'user',
    text: 'Harbor, please inspect the active task.',
    timestamp: 0,
  },
  {
    speaker: 'agent',
    text: 'I am checking the project context now.',
    timestamp: 3,
  },
];

const assistantFindings: AssistantFinding[] = [
  {
    id: 'project-state',
    assistant: 'Project scout',
    summary: 'Found one active voice milestone implementation session.',
    status: 'reported',
    timestamp: 6,
  },
];

const ttsEngines = [
  {
    id: 'piper',
    label: 'Piper',
    availability: 'available' as const,
    voices: [
      { id: 'lessac', label: 'Lessac' },
      { id: 'amy', label: 'Amy' },
    ],
  },
  {
    id: 'kokoro',
    label: 'Kokoro',
    availability: 'unavailable' as const,
    reason: 'model not provisioned',
    voices: [{ id: 'af-heart', label: 'AF Heart' }],
  },
];

describe('VoicePanel VMC5 controls', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
  });

  it('renders audio mode controls with focus-visible state and dispatches click changes', async () => {
    const onAudioModeChange = vi.fn();

    render(() => (
      <VoicePanel
        status="idle"
        duration={0}
        audioMode="push-to-talk"
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        onAudioModeChange={onAudioModeChange}
      />
    ));

    const pushButton = screen.getByTestId('audio-mode-push-to-talk');
    const holdButton = screen.getByTestId('audio-mode-hold-to-talk');
    expect(pushButton).toHaveAttribute('aria-pressed', 'true');
    expect(holdButton).toHaveAttribute('aria-pressed', 'false');

    await fireEvent.click(holdButton);
    expect(onAudioModeChange).toHaveBeenCalledWith('hold-to-talk');

    const alwaysOnButton = screen.getByTestId('audio-mode-always-on');
    alwaysOnButton.focus();
    expect(alwaysOnButton).toHaveFocus();
    expect(alwaysOnButton.className).toContain('focus-visible:outline');

    await fireEvent.click(alwaysOnButton);
    expect(onAudioModeChange).toHaveBeenCalledWith('always-on');
  });

  it('renders always-on leader and wake phrase controls', async () => {
    const onLeaderPhraseChange = vi.fn();
    const onWakePhraseChange = vi.fn();

    render(() => (
      <VoicePanel
        status="listening"
        duration={0}
        audioMode="always-on"
        leaderPhrase="Harbor"
        wakePhrase="please"
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        onLeaderPhraseChange={onLeaderPhraseChange}
        onWakePhraseChange={onWakePhraseChange}
      />
    ));

    expect(screen.getByTestId('leader-phrase-controls')).toBeInTheDocument();
    expect(screen.getByTestId('leader-phrase-input')).toHaveValue('Harbor');
    expect(screen.getByTestId('wake-phrase-input')).toHaveValue('please');

    await fireEvent.input(screen.getByTestId('leader-phrase-input'), {
      target: { value: 'Artemis' },
    });
    expect(onLeaderPhraseChange).toHaveBeenCalledWith('Artemis');

    await fireEvent.input(screen.getByTestId('wake-phrase-input'), {
      target: { value: 'now' },
    });
    expect(onWakePhraseChange).toHaveBeenCalledWith('now');
  });

  it('shows call state transitions and interruption UI while the assistant is speaking', async () => {
    const onInterruptPlayback = vi.fn();
    const onStopAudio = vi.fn();

    render(() => (
      <VoicePanel
        status="assistant-speaking"
        duration={32}
        transcript={transcript}
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        callState={{
          callId: 'call-webui',
          connectionState: 'assistant-speaking',
          sourceLabel: 'WebUI task details',
          nextSequence: 5,
          completedTurns: 2,
          closed: false,
        }}
        onInterruptPlayback={onInterruptPlayback}
        onStopAudio={onStopAudio}
      />
    ));

    expect(screen.getByTestId('voice-call-state').textContent).toContain('Assistant speaking');
    expect(screen.getByTestId('voice-call-state').textContent).toContain('next chunk 5');

    await fireEvent.click(screen.getByTestId('interrupt-playback-button'));
    expect(onInterruptPlayback).toHaveBeenCalledTimes(1);

    await fireEvent.click(screen.getByTestId('stop-audio-button'));
    expect(onStopAudio).toHaveBeenCalledTimes(1);
  });

  it('renders an explicit start call action without treating mode selection as active capture', async () => {
    const onStartAudio = vi.fn();

    render(() => (
      <VoicePanel
        status="idle"
        duration={0}
        audioMode="hold-to-talk"
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        onStartAudio={onStartAudio}
      />
    ));

    expect(screen.getByTestId('audio-mode-hold-to-talk')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('voice-call-state').textContent).toContain('No active call');
    expect(screen.getByTestId('stop-audio-button')).toBeDisabled();

    await fireEvent.click(screen.getByTestId('start-audio-button'));
    expect(onStartAudio).toHaveBeenCalledTimes(1);
  });

  it('maps legacy status values at the component boundary', () => {
    render(() => (
      <VoicePanel
        status="processing"
        duration={7}
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
      />
    ));

    expect(screen.getAllByText('Thinking')).toHaveLength(2);
    expect(screen.getByTestId('voice-call-state').textContent).toContain('Thinking');
  });

  it('renders TTS engine and voice selection including degraded engine status', async () => {
    const onTtsEngineChange = vi.fn();
    const onTtsVoiceChange = vi.fn();
    const onPreviewTtsVoice = vi.fn();

    render(() => (
      <VoicePanel
        status="idle"
        duration={0}
        ttsEngines={ttsEngines}
        selectedTtsEngineId="kokoro"
        selectedTtsVoiceId="af-heart"
        onTtsEngineChange={onTtsEngineChange}
        onTtsVoiceChange={onTtsVoiceChange}
        onPreviewTtsVoice={onPreviewTtsVoice}
      />
    ));

    expect(screen.getByTestId('tts-degraded').textContent).toContain('model not provisioned');

    await fireEvent.change(screen.getByTestId('tts-engine-select'), {
      target: { value: 'piper' },
    });
    expect(onTtsEngineChange).toHaveBeenCalledWith('piper');

    await fireEvent.change(screen.getByTestId('tts-voice-select'), {
      target: { value: 'af-heart' },
    });
    expect(onTtsVoiceChange).toHaveBeenCalledWith('af-heart');

    await fireEvent.click(screen.getByTestId('tts-preview-button'));
    expect(onPreviewTtsVoice).toHaveBeenCalledTimes(1);
  });

  it('renders TTS preview loading and error state', async () => {
    const onPreviewTtsVoice = vi.fn();

    render(() => (
      <VoicePanel
        status="idle"
        duration={0}
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        ttsPreviewLoading
        ttsPreviewError="Preview failed"
        onPreviewTtsVoice={onPreviewTtsVoice}
      />
    ));

    expect(screen.getByTestId('tts-preview-button')).toBeDisabled();
    expect(screen.getByTestId('tts-preview-button').textContent).toContain('Previewing');
    expect(screen.getByTestId('tts-preview-error').textContent).toContain('Preview failed');

    await fireEvent.click(screen.getByTestId('tts-preview-button'));
    expect(onPreviewTtsVoice).not.toHaveBeenCalled();
  });

  it('renders permission prompts and screen-context controls with stop actions', async () => {
    const onRequestMicrophonePermission = vi.fn();
    const onRequestScreenContextPermission = vi.fn();
    const onScreenContextModeChange = vi.fn();
    const onStopScreenContext = vi.fn();

    render(() => (
      <VoicePanel
        status="listening"
        duration={10}
        microphonePermission="prompt"
        screenContextPermission="denied"
        screenContextMode="screenshot-ocr"
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
        onRequestMicrophonePermission={onRequestMicrophonePermission}
        onRequestScreenContextPermission={onRequestScreenContextPermission}
        onScreenContextModeChange={onScreenContextModeChange}
        onStopScreenContext={onStopScreenContext}
      />
    ));

    expect(screen.getByTestId('permission-microphone').textContent).toContain(
      'Microphone needs permission',
    );
    expect(screen.getByTestId('permission-screen-context').textContent).toContain(
      'Screen context blocked',
    );

    await fireEvent.click(screen.getByTestId('permission-action-microphone'));
    expect(onRequestMicrophonePermission).toHaveBeenCalledTimes(1);

    await fireEvent.click(screen.getByTestId('permission-action-screen-context'));
    expect(onRequestScreenContextPermission).toHaveBeenCalledTimes(1);

    await fireEvent.click(screen.getByTestId('screen-context-vision-summary'));
    expect(onScreenContextModeChange).toHaveBeenCalledWith('vision-summary');

    await fireEvent.click(screen.getByTestId('stop-screen-context-button'));
    expect(onStopScreenContext).toHaveBeenCalledTimes(1);
  });

  it('separates transcript history from assistant findings', async () => {
    render(() => (
      <VoicePanel
        status="thinking"
        duration={18}
        transcript={transcript}
        assistantFindings={assistantFindings}
        ttsEngines={ttsEngines}
        selectedTtsEngineId="piper"
        selectedTtsVoiceId="lessac"
      />
    ));

    expect(screen.getByTestId('transcript-history').textContent).toContain(
      'Harbor, please inspect the active task.',
    );
    expect(screen.queryByTestId('assistant-findings')).not.toBeInTheDocument();

    await fireEvent.click(screen.getByTestId('voice-pane-assistants'));
    expect(screen.getByTestId('assistant-findings').textContent).toContain(
      'Found one active voice milestone implementation session.',
    );
    expect(screen.queryByTestId('transcript-history')).not.toBeInTheDocument();
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const getVoiceTtsBackends = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    getVoiceTtsBackends,
  },
}));

import Settings from '../settings';

describe('Settings voice surface', () => {
  beforeEach(() => {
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

  it('renders VMC5 voice controls on the voice tab and persists local state changes', async () => {
    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    expect(screen.getByTestId('voice-settings-tab')).toBeInTheDocument();
    expect(screen.getByTestId('audio-mode-push-to-talk')).toHaveAttribute('aria-pressed', 'true');
    await waitFor(() => {
      expect(screen.getByRole('option', { name: 'Configured Fixture (available)' })).toBeTruthy();
    });
    expect(screen.getByTestId('tts-engine-select')).toHaveValue('fixture-tts');
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('fixture-voice');
    expect(screen.getByRole('option', { name: 'Configured Piper (unavailable)' })).toBeTruthy();

    await fireEvent.click(screen.getByTestId('audio-mode-always-on'));
    expect(screen.getByTestId('audio-mode-always-on')).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('leader-phrase-input')).toHaveValue('Harbor');
    expect(screen.getByTestId('wake-phrase-input')).toHaveValue('please');
    expect(screen.getByTestId('voice-call-state').textContent).toContain('Listening');

    await fireEvent.input(screen.getByTestId('leader-phrase-input'), {
      target: { value: 'Artemis' },
    });
    await fireEvent.input(screen.getByTestId('wake-phrase-input'), {
      target: { value: 'now' },
    });
    expect(screen.getByTestId('leader-phrase-input')).toHaveValue('Artemis');
    expect(screen.getByTestId('wake-phrase-input')).toHaveValue('now');

    await fireEvent.click(screen.getByTestId('screen-context-vision-summary'));
    expect(screen.getByTestId('screen-context-vision-summary')).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByTestId('permission-screen-context').textContent).toContain(
      'Screen context granted',
    );

    await fireEvent.change(screen.getByTestId('tts-engine-select'), {
      target: { value: 'system-tts' },
    });
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('system-default');
    expect(screen.getByTestId('tts-degraded').textContent).toContain(
      'system TTS command not found',
    );
  });
});

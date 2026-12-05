/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const listExtensions = vi.hoisted(() => vi.fn());
const addExtra = vi.hoisted(() => vi.fn());
const removeExtra = vi.hoisted(() => vi.fn());
const getUserPreferences = vi.hoisted(() => vi.fn());
const getVoiceTtsBackends = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  // The Telemetry and Public Badge tabs' clients (live services); unused here.
  telemetryHealthClient: {},
  telemetryBadgeClient: {},
  apiClient: {
    listExtensions,
    addExtra,
    removeExtra,
    getUserPreferences,
    getVoiceTtsBackends,
  },
}));

vi.mock('~/lib/voice/audio-capture', () => ({
  WAV_CONTENT_TYPE: 'audio/wav',
  VoiceCaptureUnavailableError: class VoiceCaptureUnavailableError extends Error {},
  startBrowserVoiceCapture: vi.fn(),
}));

vi.mock('~/lib/voice/assistant-audio-playback', () => ({
  createAssistantAudioPlayback: () => ({
    play: vi.fn(),
    playAudio: vi.fn(),
    stop: vi.fn(),
    dispose: vi.fn(),
  }),
}));

import Settings from '../settings';

function renderSettings() {
  return render(() => (
    <MetaProvider>
      <Settings />
    </MetaProvider>
  ));
}

describe('Settings Extensions panel (D9)', () => {
  beforeEach(() => {
    getUserPreferences.mockResolvedValue({});
    getVoiceTtsBackends.mockResolvedValue({
      configSource: 'test',
      defaultTtsEngineId: null,
      engines: [],
    });
    listExtensions.mockResolvedValue({
      default: ['figma', 'playwright'],
      installed: ['figma'],
      clamped: ['playwright'],
    });
    addExtra.mockResolvedValue({
      scope: 'user',
      reference: 'aws-cli',
      default: ['figma', 'playwright', 'aws-cli'],
    });
    removeExtra.mockResolvedValue({ scope: 'user', reference: 'figma', default: ['playwright'] });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('lists the effective default Extensions with installed/clamped badges', async () => {
    renderSettings();
    fireEvent.click(screen.getByRole('tab', { name: 'Extensions' }));

    await waitFor(() => expect(screen.getByText('figma')).toBeTruthy());
    expect(screen.getByText('playwright')).toBeTruthy();
    expect(listExtensions).toHaveBeenCalledTimes(1);

    // The list-response diagnostics render as badges.
    expect(screen.getByText('installed')).toBeTruthy();
    expect(screen.getByText('clamped')).toBeTruthy();
  });

  it('adds an Extension through the client and refetches the list', async () => {
    renderSettings();
    fireEvent.click(screen.getByRole('tab', { name: 'Extensions' }));
    await waitFor(() => expect(screen.getByText('figma')).toBeTruthy());

    const input = screen.getByLabelText('Extension name to add') as HTMLInputElement;
    fireEvent.input(input, { target: { value: '  aws-cli  ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));

    await waitFor(() => expect(addExtra).toHaveBeenCalledWith({ name: 'aws-cli' }));
    // The panel refetches the list after a successful mutation.
    await waitFor(() => expect(listExtensions).toHaveBeenCalledTimes(2));
  });

  it('removes an Extension through the client and refetches the list', async () => {
    renderSettings();
    fireEvent.click(screen.getByRole('tab', { name: 'Extensions' }));
    await waitFor(() => expect(screen.getByText('figma')).toBeTruthy());

    fireEvent.click(screen.getByRole('button', { name: 'Remove figma' }));

    await waitFor(() => expect(removeExtra).toHaveBeenCalledWith('figma'));
    await waitFor(() => expect(listExtensions).toHaveBeenCalledTimes(2));
  });

  it('surfaces an error when adding an Extension fails', async () => {
    addExtra.mockRejectedValueOnce(new Error('privileged Extension rejected'));
    renderSettings();
    fireEvent.click(screen.getByRole('tab', { name: 'Extensions' }));
    await waitFor(() => expect(screen.getByText('figma')).toBeTruthy());

    const input = screen.getByLabelText('Extension name to add') as HTMLInputElement;
    fireEvent.input(input, { target: { value: 'secret-extra' } });
    fireEvent.click(screen.getByRole('button', { name: 'Add' }));

    await waitFor(() => expect(screen.getByRole('alert')).toBeTruthy());
    expect(screen.getByText('privileged Extension rejected')).toBeTruthy();
  });
});

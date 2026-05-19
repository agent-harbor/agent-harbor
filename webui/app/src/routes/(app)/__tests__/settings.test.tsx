/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

import Settings from '../settings';

describe('Settings voice surface', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders VMC5 voice controls on the voice tab and persists local state changes', async () => {
    render(() => (
      <MetaProvider>
        <Settings initialTab="voice" />
      </MetaProvider>
    ));

    expect(screen.getByTestId('voice-settings-tab')).toBeInTheDocument();
    expect(screen.getByTestId('audio-mode-push-to-talk')).toHaveAttribute('aria-pressed', 'true');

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
      target: { value: 'kokoro' },
    });
    expect(screen.getByTestId('tts-voice-select')).toHaveValue('af-heart');
  });
});

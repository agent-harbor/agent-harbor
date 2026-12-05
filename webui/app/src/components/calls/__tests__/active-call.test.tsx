/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call the shell holds (components/calls/ActiveCall.tsx; WCALL-AREQ3 and
 * WCALL-AREQ4): the answer's microphone is released once the media has its
 * own, the media closes when the call ends, and a microphone that fails
 * hangs the call up.
 *
 * Mocks, and why: the call's events are the stand-in (stand-ins/calls.ts),
 * and the media is a fake whose microphone state and close the test drives
 * and reads; a real microphone must never open in an automated run, and the
 * media itself is media.test.ts's.
 */

import { createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import type { CallMedia, CallMediaMicrophone } from '~/lib/voice/calls/media';
import type { AnsweredCall } from '~/lib/voice/calls/rings';
import { createStandInCall, STORY_URGENT_RING } from '~/stand-ins/calls';
import { ActiveCall } from '../ActiveCall';

afterEach(cleanup);

function fakeMedia() {
  const [microphone, setMicrophone] = createSignal<CallMediaMicrophone>('starting');
  let onClosed: ((why: 'closed' | 'microphone_failed') => void) | undefined;
  const close = vi.fn();
  const media: CallMedia = {
    microphone,
    framesSent: () => 0,
    // As media.ts does: muting changes only a live microphone, unmuting only a muted one.
    mute: () => {
      if (microphone() === 'live') setMicrophone('muted');
    },
    unmute: () => {
      if (microphone() === 'muted') setMicrophone('live');
    },
    close,
  };
  return {
    media,
    close,
    setMicrophone,
    start: (_callId: string, closed: (why: 'closed' | 'microphone_failed') => void) => {
      onClosed = closed;
      return media;
    },
    fail: () => onClosed?.('microphone_failed'),
  };
}

function mount() {
  const call = createStandInCall();
  const media = fakeMedia();
  const releaseMicrophone = vi.fn();
  const answered: AnsweredCall = {
    ring: STORY_URGENT_RING,
    callId: 'call-7',
    releaseMicrophone,
  };
  const onDismiss = vi.fn();
  render(() => (
    <ActiveCall
      answered={answered}
      services={{ call: call.services, startMedia: media.start }}
      onDismiss={onDismiss}
    />
  ));
  return { call, media, releaseMicrophone, onDismiss };
}

describe('ActiveCall', { timeout: 20_000 }, () => {
  it("keeps the answer's microphone until the media has its own, then releases it once", () => {
    const { media, releaseMicrophone } = mount();
    expect(releaseMicrophone).not.toHaveBeenCalled();
    media.setMicrophone('live');
    media.setMicrophone('muted');
    expect(releaseMicrophone).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('call-microphone').textContent).toBe('Microphone muted');
  });

  it('closes the media when the call ends, whoever ended it', () => {
    const { call, media, releaseMicrophone } = mount();
    call.emit({ event: 'ended', reason: 'client_closed' });
    expect(media.close).toHaveBeenCalled();
    expect(releaseMicrophone).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('call-ended').textContent).toBe(
      'The call ended when this page closed.',
    );
  });

  it('hangs the call up when the microphone fails', async () => {
    const { call, media } = mount();
    media.fail();
    await waitFor(() => expect(call.log).toContain('hangup call-7'));
    await waitFor(() => expect(screen.getByTestId('call-ended')).toBeTruthy());
  });

  it("the collapsed bar's microphone button mutes and unmutes the media (WCALL-AREQ4)", () => {
    const { media } = mount();
    media.setMicrophone('live');
    fireEvent.click(screen.getByTestId('call-collapse'));
    const toggle = screen.getByTestId('call-bar-mute');
    expect(toggle.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(toggle);
    expect(media.media.microphone()).toBe('muted');
    expect(screen.getByTestId('call-bar-mute').getAttribute('aria-pressed')).toBe('true');
    fireEvent.click(screen.getByTestId('call-bar-mute'));
    expect(media.media.microphone()).toBe('live');
  });
});

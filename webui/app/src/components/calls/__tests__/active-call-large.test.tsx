/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The answered call in large-screen mode (WCALL-AREQ9, "the call alone"): the
 * large-screen call over the whole page, in no panel or bar, with no Close
 * while the call lasts. Mocks: the call's stand-in (stand-ins/calls.ts), as
 * active-call.test.tsx.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';

import type { AnsweredCall } from '~/lib/voice/calls/rings';
import { createStandInCall, STORY_URGENT_RING } from '~/stand-ins/calls';
import { ActiveCall } from '../ActiveCall';

afterEach(cleanup);

describe('ActiveCall in large-screen mode (WCALL-AREQ9)', () => {
  it('shows the call alone, in no panel or bar', async () => {
    const call = createStandInCall();
    const answered: AnsweredCall = {
      ring: STORY_URGENT_RING,
      callId: 'call-7',
      releaseMicrophone: vi.fn(),
    };
    const onDismiss = vi.fn();
    render(() => (
      <ActiveCall
        answered={answered}
        services={{ call: call.services }}
        onDismiss={onDismiss}
        largeScreen={() => true}
      />
    ));
    const large = await screen.findByTestId('active-call-large');
    expect(large.querySelector('[data-testid="large-call"]')).toBeTruthy();
    expect(screen.queryByTestId('active-call-panel')).toBeNull();
    expect(screen.queryByTestId('active-call-bar')).toBeNull();
    await waitFor(() => expect(screen.queryByTestId('active-call-large-close')).toBeNull());
  });

  it("shows a ring as a banner in the call's flow", async () => {
    const call = createStandInCall();
    const answered: AnsweredCall = {
      ring: STORY_URGENT_RING,
      callId: 'call-7',
      releaseMicrophone: vi.fn(),
    };
    render(() => (
      <ActiveCall
        answered={answered}
        services={{ call: call.services }}
        onDismiss={vi.fn()}
        largeScreen={() => true}
        ring={<p data-testid="a-ring-banner">A call request: The weekly review</p>}
      />
    ));
    const large = await screen.findByTestId('large-call');
    expect(large.contains(screen.getByTestId('a-ring-banner'))).toBe(true);
  });
});

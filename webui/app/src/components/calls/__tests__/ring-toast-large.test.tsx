/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Rings in large-screen mode (WebUI-PRD.md WCALL-AREQ9, "Rings and toasts"): a
 * banner across the top in large-screen type instead of a toast, which never
 * moves the focus; none while the call is on the screen, where the call shows
 * the banner in its own flow (active-call-large.test.tsx). Mocks: the calls
 * stand-in (stand-ins/calls.ts), as ring-toast.test.tsx.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { createRingsVM } from '~/lib/voice/calls/rings';
import { STORY_URGENT_RING, createStandInCalls } from '~/stand-ins/calls';
import { RingToast } from '../RingToast';

afterEach(cleanup);

const flush = () => new Promise(resolve => setTimeout(resolve, 0));

describe('RingToast in large-screen mode (WCALL-AREQ9)', () => {
  it('shows a banner, not a toast, and never moves the focus', async () => {
    const before = document.createElement('button');
    document.body.append(before);
    before.focus();
    const vm = createRingsVM(createStandInCalls({ rings: [STORY_URGENT_RING] }).services);
    render(() => <RingToast vm={vm} largeScreen={() => true} inCall={() => false} />);
    await flush();
    expect(screen.getByTestId('large-ring-banners').textContent).toContain(STORY_URGENT_RING.title);
    expect(screen.queryByTestId('call-ring-toast')).toBeNull();
    expect(document.activeElement).toBe(before);
    before.remove();
  });

  it('shows none while the call is on the screen', async () => {
    const vm = createRingsVM(createStandInCalls({ rings: [STORY_URGENT_RING] }).services);
    render(() => <RingToast vm={vm} largeScreen={() => true} inCall={() => true} />);
    await flush();
    expect(screen.queryByTestId('large-ring-banners')).toBeNull();
    expect(screen.queryByTestId('call-ring-toast')).toBeNull();
  });
});

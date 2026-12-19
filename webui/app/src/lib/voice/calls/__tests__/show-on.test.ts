/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Show on…'s list (lib/voice/calls/show-on.ts; WebUI-PRD.md WCALL-AREQ9):
 * the user's online surfaces with a screen, without the one carrying the
 * call's audio, read from the hub each time it is asked.
 *
 * Mocks: the REST client's two methods are fakes, because the unit under
 * test is the choice of surfaces; the hub's `online` is tested over real HTTP
 * in crates/ah-rest-server/tests/voice_surfaces.rs, and the client's reading
 * of it in js-libs/rest-client/src/voice-rings.test.ts.
 */

import { describe, expect, it, vi } from 'vitest';
import type { VoiceKnownSurface } from '@agent-harbor/rest-client';

import { createApiShowOnServices, showOnTargets } from '../show-on';

const seen = '2026-12-12T10:00:00Z';

const surfaces: VoiceKnownSurface[] = [
  { id: 'tab-1', label: 'This browser', screen: 'desktop', lastSeenAt: seen, online: true },
  { id: 'tv-1', label: 'Living room TV', screen: 'large', lastSeenAt: seen, online: true },
  { id: 'phone', label: 'Phone', screen: 'small', lastSeenAt: seen, online: false },
  { id: 'speaker', label: 'Kitchen speaker', screen: 'none', lastSeenAt: seen, online: true },
  { id: 'undeclared', label: 'Something', lastSeenAt: seen, online: true },
  { id: 'desk', label: 'Desk', screen: 'desktop', lastSeenAt: seen, online: true },
];

describe('showOnTargets', () => {
  it('wcall_areq9_show_on_offers_online_screens_other_than_the_audio_surface', () => {
    expect(showOnTargets(surfaces, 'tab-1')).toEqual([
      { id: 'tv-1', label: 'Living room TV' },
      { id: 'desk', label: 'Desk' },
    ]);
  });

  it('offers nothing when no other screen is open', () => {
    expect(showOnTargets(surfaces.slice(0, 1), 'tab-1')).toEqual([]);
    expect(showOnTargets([], 'tab-1')).toEqual([]);
  });
});

describe('createApiShowOnServices', () => {
  it('reads the list from the hub each time, and sends the call to the one chosen', async () => {
    const api = {
      listVoiceSurfaces: vi.fn(async () => surfaces),
      showVoiceCallOn: vi.fn(async () => undefined),
    };
    const showOn = createApiShowOnServices(api, 'tab-1');
    expect(await showOn.targets()).toHaveLength(2);
    await showOn.targets();
    expect(api.listVoiceSurfaces).toHaveBeenCalledTimes(2);
    await showOn.show('call-1', 'tv-1');
    expect(api.showVoiceCallOn).toHaveBeenCalledWith('call-1', 'tv-1');
  });
});

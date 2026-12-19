/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Show on… (specs/WebUI-PRD.md WCALL-AREQ9): the surfaces a call can be
 * shown on, and sending it to one.
 *
 * The list is the user's online surfaces that have a screen, without the
 * surface that carries the call's audio (this tab, which answered it). A
 * surface is online while a page is subscribed to the ring stream as it, as
 * the hub reports it (specs/Voice-Channel.md § Surface capabilities): only an
 * open page receives the call. A surface that never declared a screen is not
 * known to have one, so it is left out too. The list is read each time Show
 * on… opens, so it is never older than the user's last look.
 */

import type { ApiClient, VoiceKnownSurface } from '@agent-harbor/rest-client';

/** A surface Show on… offers, by its label. */
export interface ShowOnTarget {
  id: string;
  label: string;
}

/** Show on…'s services for one tab. */
export interface ShowOnServices {
  /** The surfaces the call can be shown on now (module docs). */
  targets(): Promise<ShowOnTarget[]>;
  /** Shows call `callId` on surface `surfaceId`; rejects when the hub refuses. */
  show(callId: string, surfaceId: string): Promise<void>;
}

/**
 * The surfaces Show on… offers, in the hub's order (the one seen last first):
 * online, with a screen, and not `audioSurfaceId`.
 */
export function showOnTargets(
  surfaces: readonly VoiceKnownSurface[],
  audioSurfaceId: string,
): ShowOnTarget[] {
  return surfaces
    .filter(
      surface =>
        surface.online &&
        surface.id !== audioSurfaceId &&
        surface.screen !== undefined &&
        surface.screen !== 'none',
    )
    .map(({ id, label }) => ({ id, label }));
}

/** Show on… over the REST client, for the tab whose surface is `audioSurfaceId`. */
export function createApiShowOnServices(
  api: Pick<ApiClient, 'listVoiceSurfaces' | 'showVoiceCallOn'>,
  audioSurfaceId: string,
): ShowOnServices {
  return {
    targets: async () => showOnTargets(await api.listVoiceSurfaces(), audioSurfaceId),
    show: (callId, surfaceId) => api.showVoiceCallOn(callId, surfaceId),
  };
}

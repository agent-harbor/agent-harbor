/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared-session page's ViewModel (Session-Sharing M4, WTA-AREQ4): the
 * session the link names and, until the M6 permalink/token model resolves
 * them from the capability token, the owner name and share scope the link's
 * query string carries. The route reads the link; the page reads this.
 */

import type { Accessor } from 'solid-js';

import type { SharedSessionPageServices } from './services';

export interface SharedSessionLink {
  sessionId: Accessor<string>;
  ownerName: Accessor<string | undefined>;
  shareScope: Accessor<string | undefined>;
}

export interface SharedSessionPageVM extends SharedSessionLink {
  events: SharedSessionPageServices['events'];
  recording: SharedSessionPageServices['recording'];
}

export function createSharedSessionPageVM(
  services: SharedSessionPageServices,
  link: SharedSessionLink,
): SharedSessionPageVM {
  return { ...link, events: services.events, recording: services.recording };
}

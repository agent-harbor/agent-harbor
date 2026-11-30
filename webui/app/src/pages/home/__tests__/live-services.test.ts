/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's menu is the app's menu: with Sign out when the browser is
 * signed in to a hub (WSIGN-AREQ3), as the Navbar builds it.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

const platform = vi.hoisted(() => ({ webSession: null as unknown }));

vi.mock('../../../contexts/PlatformContext', () => ({
  usePlatform: () => ({
    capabilities: () => ({ mode: 'local' }),
    webSession: () => platform.webSession,
  }),
}));
vi.mock('../../../lib/api', () => ({
  apiClient: {
    listAgents: () => Promise.resolve([]),
    listSessions: () => Promise.resolve({ items: [] }),
    // The coding task's launch (POP-29): the repositories and connected servers.
    listRepositories: () => Promise.resolve({ items: [] }),
    listFleetServers: () => Promise.resolve({ servers: [] }),
  },
}));
vi.mock('@solidjs/router', () => ({
  useSearchParams: () => [{}, () => undefined],
}));
vi.mock('../changes-slot', () => ({
  createHomeChangesApi: () => ({}),
}));

import { createLiveHomeServices } from '../live-services';

const names = (sections: { items: { name: string }[] }[]) =>
  sections.flatMap(section => section.items.map(item => item.name));

describe('createLiveHomeServices', () => {
  it('offers Sign out in the menu only while signed in to a hub', () => {
    createRoot(dispose => {
      const services = createLiveHomeServices(() => undefined);
      platform.webSession = null;
      expect(names(services.menuSections!())).not.toContain('Sign out');
      platform.webSession = { user: 'someone' };
      expect(names(services.menuSections!())).toContain('Sign out');
      dispose();
    });
  });
});

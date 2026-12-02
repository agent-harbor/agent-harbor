/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * How many requests the left sidebar sends over ten minutes on a fake clock
 * (OBS-M16, the operator's request-volume review). Every read the sidebar's
 * services offer is counted: the tree's three lists, the history list and the
 * history facets. The fleet pulse is left out: it is its own component.
 */

import { createRoot } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { HOME_POLL_MS } from '../../../pages/home/config';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import type { WorkspaceTreeApi } from '../workspace-sidebar-services';
import { createWorkspaceSidebarVM } from '../workspace-sidebar-vm';

const TEN_MINUTES = 10 * 60_000;

type Counts = Record<string, number>;

/** The sidebar's tree reads, each counted. */
function countedTree(api: WorkspaceTreeApi, counts: Counts): WorkspaceTreeApi {
  const count = (name: string) => (counts[name] = (counts[name] ?? 0) + 1);
  return {
    listConversations: () => (count('conversations'), api.listConversations()),
    listInitiatives: () => (count('initiatives'), api.listInitiatives()),
    listSessions: () => (count('sessions'), api.listSessions()),
  };
}

let hidden = false;
beforeEach(() => {
  vi.useFakeTimers();
  hidden = false;
  Object.defineProperty(document, 'hidden', { configurable: true, get: () => hidden });
  Object.defineProperty(document, 'visibilityState', {
    configurable: true,
    get: () => (hidden ? 'hidden' : 'visible'),
  });
});
afterEach(() => {
  vi.useRealTimers();
});

function mount(counts: Counts) {
  const services = createStandInWorkspaceSidebarServices({
    tree: createFixtureHomeApi(),
    pollMs: HOME_POLL_MS,
    fleet: false,
    readHistory: async () => {
      counts['history'] = (counts['history'] ?? 0) + 1;
      return { ok: true as const, items: [] };
    },
  });
  services.tree = countedTree(services.tree, counts);
  const facets = services.history.facets;
  services.history.facets = () => {
    counts['facets'] = (counts['facets'] ?? 0) + 1;
    return facets();
  };
  return createRoot(dispose => {
    createWorkspaceSidebarVM(services, { selection: () => null });
    return dispose;
  });
}

describe('the sidebar over ten minutes (OBS-M16)', () => {
  it('before the lifecycle feed: three list reads every 5 s while visible', async () => {
    const counts: Counts = {};
    const dispose = mount(counts);
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    dispose();
    // One read on show, then one per 5 s tick: 1 + 120.
    expect(counts).toEqual({
      conversations: 121,
      initiatives: 121,
      sessions: 121,
      history: 1,
      facets: 1,
    });
  });
});

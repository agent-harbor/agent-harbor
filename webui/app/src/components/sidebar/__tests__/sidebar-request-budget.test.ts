/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * How many requests the left sidebar sends over ten minutes on a fake clock
 * (OBS-M16, the operator's request-volume review). Every read the sidebar's
 * services offer is counted: the tree's three lists, one session's read, the
 * history list and the history facets, and the lifecycle feed's connections.
 * The fleet pulse is left out: it is its own component.
 *
 * Before the feed (287b67a387) the sidebar read the three lists every 5 s
 * while visible: 121 of each in ten minutes, 363 tree reads in all (the first
 * commit of this change measured it with this file's harness).
 */

import { createRoot } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { POLL_HIDDEN_MS, POLL_IDLE_MS } from '../../../lib/backed-off-poll';
import { createFixtureHomeApi } from '../../../stand-ins/home';
import {
  createStandInLifecycle,
  createStandInWorkspaceSidebarServices,
  type StandInLifecycle,
} from '../../../stand-ins/sidebar';
import type { WorkspaceTreeApi } from '../workspace-sidebar-services';
import { createWorkspaceSidebarVM } from '../workspace-sidebar-vm';
import { flattenSessions, initiativeSessions } from '../workspace-tree';

const MINUTE = 60_000;
const TEN_MINUTES = 10 * MINUTE;

type Counts = Record<string, number>;

/** The sidebar's tree reads, each counted. */
function countedTree(api: WorkspaceTreeApi, counts: Counts): WorkspaceTreeApi {
  const count = (name: string) => (counts[name] = (counts[name] ?? 0) + 1);
  return {
    listConversations: () => (count('conversations'), api.listConversations()),
    listInitiatives: () => (count('initiatives'), api.listInitiatives()),
    listSessions: () => (count('sessions'), api.listSessions()),
    getSession: id => (count('session'), api.getSession!(id)),
  };
}

let hidden = false;
const setHidden = (value: boolean) => {
  hidden = value;
  document.dispatchEvent(new Event('visibilitychange'));
};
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

function mount(counts: Counts, lifecycle: StandInLifecycle | false) {
  const services = createStandInWorkspaceSidebarServices({
    tree: createFixtureHomeApi(),
    lifecycle,
    pollMs: POLL_IDLE_MS,
    fleet: false,
    readHistory: async () => {
      counts['history'] = (counts['history'] ?? 0) + 1;
      return { ok: true as const, items: [] };
    },
  });
  services.pollHiddenMs = POLL_HIDDEN_MS;
  services.tree = countedTree(services.tree, counts);
  const facets = services.history.facets;
  services.history.facets = () => {
    counts['facets'] = (counts['facets'] ?? 0) + 1;
    return facets();
  };
  return createRoot(dispose => {
    const vm = createWorkspaceSidebarVM(services, { selection: () => null });
    return { vm, dispose };
  });
}

/** A session's status as the tree shows it, wherever it is. */
const statusOf = (vm: ReturnType<typeof mount>['vm'], id: string) => {
  const t = vm.tree();
  const forest = [...t.initiatives.flatMap(initiativeSessions), ...t.history];
  return flattenSessions(forest).find(entry => entry.node.id === id)?.node.status;
};

describe('the sidebar over ten minutes (OBS-M16)', () => {
  it('with the lifecycle feed up: the sessions once, the other lists every 15 s', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { dispose } = mount(counts, lifecycle);
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    dispose();
    // One read on show, then one per 15 s tick: 1 + 40.
    expect(counts).toEqual({
      conversations: 41,
      initiatives: 41,
      sessions: 1,
      history: 1,
      facets: 1,
    });
    expect(lifecycle.connections()).toBe(1);
  });

  it('with the feed up and a session that starts, runs and ends: one read of that session', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { vm, dispose } = mount(counts, lifecycle);
    await vi.advanceTimersByTimeAsync(MINUTE + 1);
    lifecycle.start({ id: 'sess-live', title: 'A live session', status: 'queued', inbox: 0 });
    await vi.advanceTimersByTimeAsync(MINUTE);
    expect(statusOf(vm, 'sess-live')).toBe('queued');
    lifecycle.setStatus('sess-live', 'running');
    await vi.advanceTimersByTimeAsync(0);
    expect(statusOf(vm, 'sess-live')).toBe('running');
    await vi.advanceTimersByTimeAsync(3 * MINUTE);
    lifecycle.setStatus('sess-live', 'completed');
    await vi.advanceTimersByTimeAsync(0);
    expect(statusOf(vm, 'sess-live')).toBe('completed');
    await vi.advanceTimersByTimeAsync(TEN_MINUTES - 5 * MINUTE - 1);
    dispose();
    // The new session is read once, and conversations and initiatives with it
    // (it may belong to a plan); that read stands in for the next tick, which
    // finds it too recent. Its status changes cost nothing.
    expect(counts).toEqual({
      conversations: 41,
      initiatives: 41,
      sessions: 1,
      session: 1,
      history: 1,
      facets: 1,
    });
  });

  it('with the feed down (501): all three lists every 15 s, and the feed retried with backoff', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    lifecycle.available(false);
    const { dispose } = mount(counts, lifecycle);
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    dispose();
    expect(counts).toEqual({
      conversations: 41,
      initiatives: 41,
      sessions: 41,
      history: 1,
      facets: 1,
    });
    // At 0, about 1, 3 and 7 minutes (60 s doubling, jittered by up to 20 %).
    expect(lifecycle.connections()).toBe(4);
  });

  it('without a feed at all: the same slow poll for all three', async () => {
    const counts: Counts = {};
    const { dispose } = mount(counts, false);
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    dispose();
    expect(counts).toEqual({
      conversations: 41,
      initiatives: 41,
      sessions: 41,
      history: 1,
      facets: 1,
    });
  });

  it('reads nothing while hidden, follows the feed, and catches up once when shown', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { vm, dispose } = mount(counts, lifecycle);
    await vi.advanceTimersByTimeAsync(1);
    setHidden(true);
    lifecycle.setStatus('sess-ux-home', 'paused');
    lifecycle.start({
      id: 'sess-hidden',
      title: 'Started while hidden',
      status: 'running',
      inbox: 0,
    });
    await vi.advanceTimersByTimeAsync(TEN_MINUTES);
    // The change of a session the tree holds is applied without a read.
    expect(statusOf(vm, 'sess-ux-home')).toBe('paused');
    expect(counts).toEqual({
      conversations: 1,
      initiatives: 1,
      sessions: 1,
      history: 1,
      facets: 1,
    });
    setHidden(false);
    await vi.advanceTimersByTimeAsync(1);
    dispose();
    expect(statusOf(vm, 'sess-hidden')).toBe('running');
    expect(counts).toEqual({
      conversations: 2,
      initiatives: 2,
      sessions: 1,
      session: 1,
      history: 1,
      facets: 1,
    });
  });

  it('draws the lists at most 1.5 s after they arrive when the session list is slow, then fills in the sessions', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const tree = createFixtureHomeApi();
    const slow: WorkspaceTreeApi = {
      ...tree,
      listSessions: () =>
        new Promise(resolve => setTimeout(() => resolve(tree.listSessions()), 5_000)),
    };
    const services = createStandInWorkspaceSidebarServices({
      tree: createFixtureHomeApi(),
      lifecycle,
      pollMs: POLL_IDLE_MS,
      fleet: false,
    });
    services.tree = { ...countedTree(services.tree, counts), listSessions: slow.listSessions };
    const { vm, dispose } = createRoot(d => ({
      vm: createWorkspaceSidebarVM(services, { selection: () => null }),
      dispose: d,
    }));
    await vi.advanceTimersByTimeAsync(1_400);
    expect(vm.tree().conversations.active).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(200);
    // The cap passed: conversations and plans are drawn without the sessions.
    expect(vm.tree().conversations.active.length).toBeGreaterThan(0);
    expect(statusOf(vm, 'sess-ux-home')).toBeUndefined();
    await vi.advanceTimersByTimeAsync(5_000);
    expect(statusOf(vm, 'sess-ux-home')).toBe('running');
    dispose();
  });

  it('re-reads the session list when the feed says resync', async () => {
    const counts: Counts = {};
    const lifecycle = createStandInLifecycle(createFixtureHomeApi());
    const { dispose } = mount(counts, lifecycle);
    await vi.advanceTimersByTimeAsync(1);
    lifecycle.resync();
    await vi.advanceTimersByTimeAsync(1);
    dispose();
    expect(counts['sessions']).toBe(2);
  });
});

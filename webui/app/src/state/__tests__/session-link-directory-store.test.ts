/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal links' session directory store
 * (specs/WebUI-Terminal-Links.md § "Session directory").
 *
 * Mocks, and why: the session-list read and the clock are injected, so the
 * test controls when a read resolves or fails and how much time has passed —
 * what is under test is the throttle and the keep-the-last-good-list rule, not
 * the REST call (covered by the rest-client tests).
 */

import { describe, expect, it } from 'vitest';

import type { Session } from '@agent-harbor/rest-client';

import { createSessionLinkDirectoryStore, directoryEntryOf } from '../session-link-directory-store';

function session(id: string, description?: string, host?: string): Session {
  return {
    id,
    status: 'running',
    createdAt: '2026-11-05T00:00:00Z',
    updatedAt: '2026-11-05T00:00:00Z',
    prompt: '',
    vcs: {},
    runtime: { type: 'local' },
    agent: { type: 'claude', version: 'latest' },
    links: { self: '', events: '', logs: '' },
    ...(description ? { description } : {}),
    ...(host ? { workspace: { snapshotProvider: 'none', mountPath: '', host } } : {}),
  } as Session;
}

describe('session link directory store', () => {
  it('tlink_directory_store_reads_once_then_throttles', async () => {
    let now = 0;
    let reads = 0;
    const store = createSessionLinkDirectoryStore({
      listSessions: async () => {
        reads += 1;
        return [
          session('6c1e2a4f-0000-4000-8000-00000000000b', 'webui-term@agent-upgrades', 'host-3'),
        ];
      },
      now: () => now,
    });
    expect(store.current()).toBeUndefined();
    const first = await store.refresh();
    expect(first?.resolveId('6c1e2a4f')).toEqual({
      kind: 'match',
      id: '6c1e2a4f-0000-4000-8000-00000000000b',
    });
    expect(first?.findNames('host-3:webui-term@agent-upgrades')).toHaveLength(1);
    // Within 30 s a refresh is the directory already held, without a read.
    now = 29_999;
    expect(await store.refresh()).toBe(first);
    expect(reads).toBe(1);
    now = 30_000;
    await store.refresh();
    expect(reads).toBe(2);
  });

  it('tlink_directory_store_shares_a_read_and_keeps_the_last_good_list', async () => {
    let now = 0;
    let fail = false;
    let reads = 0;
    const store = createSessionLinkDirectoryStore({
      listSessions: async () => {
        reads += 1;
        if (fail) throw new Error('429');
        return [session('6c1e2a4f-0000-4000-8000-00000000000b')];
      },
      now: () => now,
    });
    const [a, b] = await Promise.all([store.refresh(), store.refresh()]);
    expect(reads).toBe(1);
    expect(a).toBe(b);
    fail = true;
    now = 60_000;
    expect(await store.refresh()).toBe(a);
    expect(store.current()).toBe(a);
  });

  it('tlink_areq9_a_superseded_handle_is_not_the_sessions_handle', () => {
    // Session-Handles.md SH-AREQ5: a session keeps a handle that moved on,
    // marked superseded; links name the session that holds it now.
    const handle = {
      scope: 'host' as const,
      qualifier: 'nixos-ci-bare-003',
      name: 'hub-launch',
      display: 'nixos-ci-bare-003:hub-launch',
    };
    const holder = { ...session('a1', 'Hub launch', 'nixos-ci-bare-003'), handle };
    const former = {
      ...session('a0', 'Hub launch', 'nixos-ci-bare-003'),
      handle: { ...handle, superseded: true },
    };
    expect(directoryEntryOf(holder)).toEqual({
      id: 'a1',
      label: 'Hub launch',
      host: 'nixos-ci-bare-003',
      handle: 'nixos-ci-bare-003:hub-launch',
    });
    expect(directoryEntryOf(former)).toEqual({
      id: 'a0',
      label: 'Hub launch',
      host: 'nixos-ci-bare-003',
      handle: 'nixos-ci-bare-003:hub-launch',
      handleSuperseded: true,
    });
    // A string, or an object without `display`, is no handle.
    expect(directoryEntryOf({ ...session('a2'), handle: {} } as unknown as Session)).toEqual({
      id: 'a2',
    });
    expect(
      directoryEntryOf({ ...session('a3'), handle: 'nixos-ci-bare-003:x' } as unknown as Session),
    ).toEqual({ id: 'a3' });
  });
});

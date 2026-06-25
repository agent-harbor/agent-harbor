/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import { SessionCardVM } from '~/viewmodel/session-card-vm';
import { getSessions } from './server-data';

describe('server-data session normalization', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('preserves workspace metadata so SSR cards can label local recording sessions', async () => {
    const response = {
      items: [
        {
          id: 'session-local-1',
          status: 'running',
          started_at: '2026-06-25T08:00:00Z',
          task: {
            prompt: 'Review local workspace session',
          },
          vcs: {
            repo_url: null,
            branch: null,
            commit: null,
          },
          runtime: {
            type: 'local',
          },
          workspace: {
            snapshotProvider: 'in_place',
            mountPath: '/home/zahary/ah/security/agent-harbor',
          },
          agent: {
            agent: {
              software: 'Codex',
              version: 'latest',
            },
            model: 'gpt-5.5',
            count: 1,
          },
          links: {
            self: '/api/v1/sessions/session-local-1',
            events: '/api/v1/sessions/session-local-1/events',
            logs: '/api/v1/sessions/session-local-1/logs',
          },
        },
      ],
      total: 1,
    };
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify(response), {
        status: 200,
        headers: {
          'Content-Type': 'application/json',
        },
      });
    });
    vi.stubGlobal('fetch', fetchMock);

    const sessions = await getSessions();
    const session = sessions.items[0];

    expect(session?.workspace?.mountPath).toBe('/home/zahary/ah/security/agent-harbor');

    const vm = new SessionCardVM({
      session: session!,
      isSelected: false,
      sessionStatus: session!.status,
      activityLines: ['', '', ''],
      canStop: true,
      canCancel: true,
      onSelect: () => {},
      onStop: () => {},
      onCancel: () => {},
    });
    expect(vm.viewProps.repoName).toBe('agent-harbor');
    expect(vm.viewProps.agentType).toBe('Codex');
  });
});

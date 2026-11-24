/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';
import { appendFileSync, mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';

import { afterEach, describe, expect, it, vi } from 'vitest';

import { SessionCardVM } from '@agent-harbor/webui-shared/viewmodel/session-card-vm';
import { getSessions, getUserTeams } from './server-data';

function writeTestLog(name: string, body: string): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, body);
  return path;
}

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

  it('omits teamId for org-level options and preserves team-scoped options', async () => {
    const response = {
      teams: [
        { org_id: 'org-a', label: 'Org A' },
        { org_id: 'org-a', team_id: 'team-a', name: 'Team A' },
        { team_id: 'orphan-team', label: 'Filtered orphan' },
      ],
    };
    const logPath = writeTestLog(
      'server-data-team-options-exact-optional',
      `response=${JSON.stringify(response)}\n`,
    );
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify(response), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
      ),
    );

    const teams = await getUserTeams();
    appendFileSync(logPath, `teams=${JSON.stringify(teams)}\n`);

    expect(teams, `log: ${logPath}`).toEqual([
      { orgId: 'org-a', label: 'Org A' },
      { orgId: 'org-a', teamId: 'team-a', label: 'Team A' },
    ]);
    expect(Object.hasOwn(teams[0]!, 'teamId'), `log: ${logPath}`).toBe(false);
  });
});

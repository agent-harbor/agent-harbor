/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import type { Session, TaskSessionInfo } from '~/lib/api';
import {
  buildStandaloneSessionDagFromSessionList,
  resolveSelectedLeafSessionId,
} from '@agent-harbor/webui-shared/viewmodel/task-details-session-resolution-vm';

function session(overrides: Partial<TaskSessionInfo> & { id: string }): TaskSessionInfo {
  return {
    status: 'running',
    started_at: '2026-05-13T10:00:00Z',
    ...overrides,
  };
}

function restSession(overrides: Partial<Session> & { id: string }): Session {
  const { id, ...rest } = overrides;
  return {
    id,
    status: 'running',
    createdAt: '2026-06-27T08:00:00Z',
    updatedAt: '2026-06-27T08:05:00Z',
    prompt: 'ah review security-lifecycle reviewer',
    vcs: {},
    runtime: { type: 'local' },
    workspace: {
      snapshotProvider: 'remote-devcontainer',
      mountPath: '/work/agent-harbor',
    },
    agent: {
      type: 'claude',
      version: 'latest',
      count: 1,
    },
    links: {
      self: `/api/v1/sessions/${id}`,
      events: `/api/v1/sessions/${id}/events`,
      logs: `/api/v1/sessions/${id}/logs`,
    },
    ...rest,
  };
}

function startingPointImageBaseSnapshot(
  id: string,
  contentId: string,
): NonNullable<Session['baseSnapshot']> {
  return {
    kind: 'starting-point-image',
    id,
    contentId,
  } as unknown as NonNullable<Session['baseSnapshot']>;
}

function startingPointImageSelection(
  id: string,
  selectedArtifactIdentity: string,
  fallbackReason: string,
): NonNullable<Session['startingPointSelection']> {
  return {
    kind: 'image-backed',
    startingPointId: id,
    selectedArtifactIdentity,
    fallbackReason,
  };
}

describe('test_task_details_selected_leaf_session_resolution', () => {
  it('uses the root session when the task only has one root session', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        sessions: [session({ id: 'root-session' })],
      }),
    ).toBe('root-session');
  });

  it('walks from a route session id to its single leaf descendant', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'root-session',
        sessions: [
          session({ id: 'root-session' }),
          session({ id: 'implementation-leaf', parentSessionIds: ['root-session'] }),
        ],
      }),
    ).toBe('implementation-leaf');
  });

  it('honors a selected leaf in a multi-leaf task graph', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        selectedSessionId: 'review-leaf',
        sessions: [
          session({ id: 'root-session' }),
          session({ id: 'implementation-leaf', parentSessionIds: ['root-session'] }),
          session({ id: 'review-leaf', parentSessionIds: ['root-session'] }),
        ],
      }),
    ).toBe('review-leaf');
  });

  it('does not use the task id or stale selection as a session id', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        selectedSessionId: 'deleted-session',
        sessions: [
          session({ id: 'root-session', status: 'completed' }),
          session({
            id: 'older-completed-leaf',
            parentSessionIds: ['root-session'],
            status: 'completed',
            started_at: '2026-05-13T10:01:00Z',
          }),
          session({
            id: 'active-leaf',
            parentSessionIds: ['root-session'],
            status: 'running',
            started_at: '2026-05-13T10:02:00Z',
          }),
        ],
      }),
    ).toBe('active-leaf');
  });

  it('treats compaction continuations as leaf descendants of their source session', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'root-session',
        sessions: [
          session({ id: 'root-session', status: 'completed' }),
          session({
            id: 'root-session-continuation',
            continuesFrom: 'root-session',
            status: 'running',
            started_at: '2026-05-13T10:03:00Z',
          }),
        ],
      }),
    ).toBe('root-session-continuation');
  });

  it('builds a standalone session DAG from linked VM/devcontainer children', () => {
    const dag = buildStandaloneSessionDagFromSessionList({
      routeSessionId: 'review-parent',
      sessions: [
        restSession({ id: 'unrelated-session' }),
        restSession({ id: 'review-parent' }),
        restSession({
          id: 'devcontainer-child',
          createdAt: '2026-06-27T08:01:00Z',
          runtime: {
            type: 'devcontainer',
            devcontainerPath: 'ah-linux-nixos-24.11-agent-harbor:startingpoint',
          },
          workspace: {
            snapshotProvider: 'devcontainer',
            mountPath: '/home/agent/agent-harbor',
          },
          parentSessionIds: ['review-parent'],
        }),
      ],
    });

    expect(dag.map(item => item.id)).toEqual(['review-parent', 'devcontainer-child']);
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'review-parent',
        sessions: dag,
      }),
    ).toBe('devcontainer-child');
  });

  it('wsid_areq1_the_standalone_dag_carries_each_sessions_handle_as_sent', () => {
    const dag = buildStandaloneSessionDagFromSessionList({
      routeSessionId: 'p',
      sessions: [
        restSession({
          id: 'p',
          handle: { scope: 'host', qualifier: 'm1', name: 'planner', display: 'm1:planner' },
        }),
        restSession({
          id: 'c',
          parentSessionIds: ['p'],
          handle: { scope: 'host', qualifier: 'm1', name: 'planner.2', display: 'm1:planner.2' },
        }),
        restSession({ id: 'd', parentSessionIds: ['p'] }),
      ],
    });
    const byId = new Map(dag.map(item => [item.id, item]));
    expect(byId.get('p')?.handle?.display).toBe('m1:planner');
    expect(byId.get('c')?.handle?.display).toBe('m1:planner.2');
    expect(byId.get('d')?.handle).toBeUndefined();
  });

  it('preserves image-backed starting-point artifact and fallback metadata for Task Details', () => {
    const dag = buildStandaloneSessionDagFromSessionList({
      routeSessionId: 'review-parent',
      sessions: [
        restSession({
          id: 'review-parent',
          baseSnapshot: startingPointImageBaseSnapshot(
            'sp-m66-selected',
            'sp-artifact-sha256-m66-selected',
          ),
          startingPointSelection: startingPointImageSelection(
            'sp-m66-selected',
            'sp-artifact-sha256-m66-selected',
            'no exact Layer-4 image artifact matched the requested clean starting point',
          ),
          startingPointFallbackReason:
            'no exact Layer-4 image artifact matched the requested clean starting point',
        }),
        restSession({
          id: 'devcontainer-child',
          createdAt: '2026-06-27T08:01:00Z',
          parentSessionIds: ['review-parent'],
          baseSnapshot: startingPointImageBaseSnapshot(
            'sp-m66-child-selected',
            'sp-artifact-sha256-m66-child-selected',
          ),
          startingPointSelection: startingPointImageSelection(
            'sp-m66-child-selected',
            'sp-artifact-sha256-m66-child-selected',
            'child launch rebuilt from Layer-3 because the cached child image was stale',
          ),
          startingPointFallbackReason:
            'child launch rebuilt from Layer-3 because the cached child image was stale',
        }),
      ],
    });

    expect(dag).toHaveLength(2);
    expect(dag[0]?.baseSnapshot).toEqual({
      kind: 'starting-point-image',
      id: 'sp-m66-selected',
      contentId: 'sp-artifact-sha256-m66-selected',
    });
    expect(dag[0]?.startingPointFallbackReason).toBe(
      'no exact Layer-4 image artifact matched the requested clean starting point',
    );
    expect(dag[0]?.startingPointSelection).toEqual({
      kind: 'image-backed',
      startingPointId: 'sp-m66-selected',
      selectedArtifactIdentity: 'sp-artifact-sha256-m66-selected',
      fallbackReason: 'no exact Layer-4 image artifact matched the requested clean starting point',
    });
    expect(dag[1]?.baseSnapshot).toEqual({
      kind: 'starting-point-image',
      id: 'sp-m66-child-selected',
      contentId: 'sp-artifact-sha256-m66-child-selected',
    });
    expect(dag[1]?.startingPointFallbackReason).toBe(
      'child launch rebuilt from Layer-3 because the cached child image was stale',
    );
    expect(dag[1]?.startingPointSelection).toEqual({
      kind: 'image-backed',
      startingPointId: 'sp-m66-child-selected',
      selectedArtifactIdentity: 'sp-artifact-sha256-m66-child-selected',
      fallbackReason: 'child launch rebuilt from Layer-3 because the cached child image was stale',
    });
  });
});

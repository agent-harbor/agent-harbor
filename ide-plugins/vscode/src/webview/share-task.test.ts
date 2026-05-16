/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { createShareTaskRequest } from './share-task.js';
import { withTestLog } from '../__tests__/test-log.js';

describe('VS Code Share Task request mapping', () => {
  it('unit_vscode_share_task_uses_root_branch_and_24h_ttl', () =>
    withTestLog('unit_vscode_share_task_uses_root_branch_and_24h_ttl', async log => {
      const request = createShareTaskRequest({
        taskId: 'task-share-1',
        rootSessionId: 'session-root',
        sessions: [
          { id: 'session-child', branchId: 'branch-child' },
          { id: 'session-root', branchId: 'branch-root' },
        ],
      });

      await log.append(JSON.stringify(request));
      expect(request).toEqual({
        identifier: 'branch-root',
        scope: 'branch',
        ttl: '24h',
      });
    }));

  it('unit_vscode_share_task_falls_back_to_first_session_branch', () =>
    withTestLog('unit_vscode_share_task_falls_back_to_first_session_branch', async log => {
      const request = createShareTaskRequest(
        {
          taskId: 'task-share-2',
          rootSessionId: 'session-root-without-branch',
          sessions: [
            { id: 'session-root-without-branch' },
            { id: 'session-child', branchId: 'branch-child' },
          ],
        },
        '6h',
      );

      await log.append(JSON.stringify(request));
      expect(request).toEqual({
        identifier: 'branch-child',
        scope: 'branch',
        ttl: '6h',
      });
    }));

  it('unit_vscode_share_task_rejects_tasks_without_branch', () =>
    withTestLog('unit_vscode_share_task_rejects_tasks_without_branch', () => {
      expect(
        createShareTaskRequest({
          taskId: 'task-without-branch',
          rootSessionId: 'session-root',
          sessions: [{ id: 'session-root' }],
        }),
      ).toBeUndefined();
    }));
});

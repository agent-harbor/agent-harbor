/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sidebar webview's task status and Resume button, rendered to HTML (the
 * vitest config compiles Solid for the server). A stopped or interrupted
 * task shows its own state with a resumable marker and a Resume button, not
 * the raw status (operator decision 2026-11-12, decision 5).
 */

import { renderToString } from 'solid-js/web';
import { describe, expect, it } from 'vitest';

import { withTestLog } from '../__tests__/test-log.js';
import { TaskStatusLabel, webviewTaskStatus } from './task-status.js';

function render(
  sessions: Array<{ id: string; status: string; createdAt?: string }>,
  fallback: string,
) {
  const status = webviewTaskStatus('task-1', sessions, fallback);
  return {
    status,
    html: renderToString(() =>
      TaskStatusLabel({ taskId: 'task-1', status, onResume: () => undefined }),
    ),
  };
}

describe('sidebar webview task status', () => {
  it('unit_vscode_webview_stopped_task_shows_stopped_resumable_and_resume', () =>
    withTestLog(
      'unit_vscode_webview_stopped_task_shows_stopped_resumable_and_resume',
      async log => {
        const { status, html } = render([{ id: 's-1', status: 'stopped' }], 'failed');
        await log.append(html);

        expect(status).toEqual({ text: 'Stopped', status: 'stopped', resumable: true });
        expect(html).toContain('Stopped');
        expect(html).toContain('data-testid="task-status-resumable"');
        expect(html).toContain('data-testid="task-resume"');
        expect(html).not.toContain('failed');
      },
    ));

  it('unit_vscode_webview_interrupted_beside_failed_shows_interrupted', () =>
    withTestLog('unit_vscode_webview_interrupted_beside_failed_shows_interrupted', async log => {
      const { status, html } = render(
        [
          { id: 's-failed', status: 'failed', createdAt: '2026-11-14T10:05:00Z' },
          { id: 's-int', status: 'interrupted', createdAt: '2026-11-14T10:00:00Z' },
        ],
        'failed',
      );
      await log.append(html);

      expect(status.text).toBe('Interrupted');
      expect(status.resumable).toBe(true);
      expect(html).toContain('data-testid="task-resume"');
    }));

  it('unit_vscode_webview_other_statuses_keep_the_shared_status_and_no_resume', () =>
    withTestLog(
      'unit_vscode_webview_other_statuses_keep_the_shared_status_and_no_resume',
      async log => {
        const failed = render([{ id: 's-1', status: 'failed' }], 'failed');
        const live = render(
          [
            { id: 's-1', status: 'stopped' },
            { id: 's-2', status: 'running' },
          ],
          'running',
        );
        await log.append(`${failed.html}\n${live.html}`);

        expect(failed.status).toEqual({ text: 'failed', status: 'failed', resumable: false });
        expect(failed.html).not.toContain('task-resume');
        expect(live.status.text).toBe('running');
        expect(live.html).not.toContain('task-resume');
      },
    ));
});

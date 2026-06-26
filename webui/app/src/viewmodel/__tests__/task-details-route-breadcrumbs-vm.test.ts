/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { buildTaskDetailsRouteBreadcrumbLabels } from '../task-details-route-breadcrumbs-vm';

describe('buildTaskDetailsRouteBreadcrumbLabels', () => {
  it('uses the concrete workspace name instead of the generic workspace literal', () => {
    const labels = buildTaskDetailsRouteBreadcrumbLabels({
      taskId: 'a210f158-5512-49d7-913a-1c815b451eff',
      workspaceName: 'agent-harbor',
    });

    expect(labels.map(label => label.label)).toEqual([
      'agent-harbor',
      'session-a210f158-5512-49d7-913a-1c815b451eff',
      'Task a210f158-5512-49d7-913a-1c815b451eff',
    ]);
    expect(labels[0]?.label).not.toBe('workspace');
  });

  it('returns no breadcrumbs before the session id is known', () => {
    expect(
      buildTaskDetailsRouteBreadcrumbLabels({
        taskId: undefined,
        workspaceName: 'agent-harbor',
      }),
    ).toEqual([]);
  });

  it('uses a neutral fallback when workspace metadata is unavailable', () => {
    expect(
      buildTaskDetailsRouteBreadcrumbLabels({
        taskId: 'session-1',
        workspaceName: '',
      }).map(label => label.label),
    ).toEqual(['Unknown', 'session-session-1', 'Task session-1']);
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  buildTaskDetailsRouteBreadcrumbLabels,
  buildTaskDetailsSessionOptionLabel,
  compactTaskDetailsOpaqueId,
} from '../task-details-route-breadcrumbs-vm';

describe('buildTaskDetailsRouteBreadcrumbLabels', () => {
  it('uses the concrete workspace name instead of the generic workspace literal', () => {
    const labels = buildTaskDetailsRouteBreadcrumbLabels({
      taskId: 'a210f158-5512-49d7-913a-1c815b451eff',
      workspaceName: 'agent-harbor',
    });

    expect(labels.map(label => label.label)).toEqual([
      'agent-harbor',
      'session-a210f158-551...5b451eff',
      'Task a210f158-551...5b451eff',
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
    ).toEqual(['Unknown', 'session-1', 'Task session-1']);
  });

  it('compacts long VM session identifiers without duplicating the session prefix', () => {
    const labels = buildTaskDetailsRouteBreadcrumbLabels({
      taskId:
        'vm-session-ah-linux-nixos-24.11-agent-harbor-startingpoint-ce783cc5d-dirty-4d94b09c7efd-ecdbce7f-6a66-4bef-8337-37e317a13d41',
      workspaceName: 'agent-harbor',
    });

    expect(labels.map(label => label.label)).toEqual([
      'agent-harbor',
      'vm-session-a...17a13d41',
      'Task vm-session-a...17a13d41',
    ]);
  });
});

describe('Task Details session selector labels', () => {
  it('compacts long VM session identifiers used by live review child sessions', () => {
    const label = buildTaskDetailsSessionOptionLabel({
      role: 'session',
      id: 'vm-session-ah-agent-7a02a8861fa144c9b4ae5b8f22c7c65e-df689ca3-accd-48ad-888a-2c03134edb73',
    });

    expect(label).toBe('session vm-session-a...134edb73');
    expect(label.length).toBeLessThan(50);
  });

  it('keeps short ids readable and defaults blank roles to session', () => {
    expect(buildTaskDetailsSessionOptionLabel({ role: ' ', id: 'session-1' })).toBe(
      'session session-1',
    );
  });

  it('preserves short opaque ids without adding ellipses', () => {
    expect(compactTaskDetailsOpaqueId('session-1')).toBe('session-1');
  });
});

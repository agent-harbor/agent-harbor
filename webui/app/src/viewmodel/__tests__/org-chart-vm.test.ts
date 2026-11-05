/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the pure derivations of the Org-Chart & Heartbeat view-model
 * (Workspace-Templates M6). No mocks: the inputs are contract-typed fixtures.
 * The view-model's collaborators (REST client, scheduler) are exercised through
 * the route in `routes/(app)/__tests__/org-chart.test.tsx`.
 */

import { describe, expect, it } from 'vitest';
import type { DepartmentScheduleHeartbeat } from '@agent-harbor/rest-client';

import { departmentOwnerChart, zeroHumanOfflineChart } from '~/test/fixtures/org-chart';
import {
  breakerGauge,
  chainPosition,
  envelopeLabel,
  findScheduledTask,
  formatUsd,
  groupRolesByDepartment,
  heartbeatHealth,
  highlightedChain,
  relativeTime,
  roleAuthorityLabel,
  runNowBlockedReason,
} from '../org-chart-vm';

const schedule = (
  patch: Partial<DepartmentScheduleHeartbeat> = {},
): DepartmentScheduleHeartbeat => ({
  id: 'hb',
  kind: 'schedule',
  enabled: true,
  ...patch,
});

describe('breakerGauge', () => {
  it('draws an observed window as a percentage of its ceiling', () => {
    const gauge = breakerGauge(departmentOwnerChart().circuitBreaker);
    expect(gauge.badge).toBe('ARMED');
    expect(gauge.windows[1]).toMatchObject({ window: 'monthly', tone: 'ok', percent: 16.48 });
  });

  it('warns near the ceiling and trips at it, clamping the meter to 100', () => {
    const breaker = departmentOwnerChart().circuitBreaker;
    breaker.monthly = { ceilingUsd: 100, spentUsd: 85, usedPercent: 85, exhausted: false };
    expect(breakerGauge(breaker).windows[1]?.tone).toBe('warn');
    breaker.state = 'tripped';
    breaker.monthly = { ceilingUsd: 100, spentUsd: 130, usedPercent: 130, exhausted: true };
    const gauge = breakerGauge(breaker);
    expect(gauge.windows[1]).toMatchObject({ tone: 'tripped', percent: 100 });
    expect(gauge.explanation).toContain('Autonomous spend is blocked');
  });

  it('explains an invalid reading that tripped fail-closed', () => {
    const breaker = departmentOwnerChart().circuitBreaker;
    breaker.state = 'tripped';
    breaker.invalidObservation = true;
    expect(breakerGauge(breaker).explanation).toContain('invalid');
  });

  it('never turns a missing reading into a number', () => {
    const gauge = breakerGauge(zeroHumanOfflineChart().circuitBreaker);
    expect(gauge.badge).toBe('UNOBSERVED');
    for (const window of gauge.windows) {
      expect(window.tone).toBe('unobserved');
      expect(window.percent).toBeUndefined();
    }
    expect(gauge.explanation).toContain('not a safe state');
  });

  it('reports a window without a ceiling and an unlimited breaker', () => {
    const breaker = zeroHumanOfflineChart().circuitBreaker;
    breaker.state = 'unlimited';
    breaker.daily = {};
    breaker.monthly = {};
    breaker.escalationTargetRole = undefined as never;
    breaker.escalationPeople = [];
    const gauge = breakerGauge(breaker);
    expect(gauge.windows.map(w => w.tone)).toEqual(['no-ceiling', 'no-ceiling']);
    expect(gauge.escalation).toBe('No page target configured');
  });
});

describe('heartbeatHealth', () => {
  it('is never healthy without a scheduler reading', () => {
    expect(heartbeatHealth(schedule())).toBe('not-observed');
    expect(heartbeatHealth(schedule({ live: { paused: false } }))).toBe('not-observed');
  });

  it('maps the latest run status and the paused and disabled flags', () => {
    const live = (
      lastRunStatus: NonNullable<DepartmentScheduleHeartbeat['live']>['lastRunStatus'],
    ) => schedule({ live: { paused: false, ...(lastRunStatus ? { lastRunStatus } : {}) } });
    expect(heartbeatHealth(live('succeeded'))).toBe('healthy');
    expect(heartbeatHealth(live('running'))).toBe('running');
    expect(heartbeatHealth(live('misfired'))).toBe('misfired');
    expect(heartbeatHealth(live('failed'))).toBe('failed');
    expect(heartbeatHealth(schedule({ live: { paused: true, lastRunStatus: 'succeeded' } }))).toBe(
      'paused',
    );
    expect(heartbeatHealth(schedule({ enabled: false }))).toBe('disabled');
  });
});

describe('Run Now resolution', () => {
  const task = { id: 'task-1', name: 'hb', status: 'Enabled' } as never;

  it('joins a schedule to the scheduled task of the same name, as the server does', () => {
    expect(findScheduledTask(schedule(), [task])).toBe(task);
    expect(findScheduledTask(schedule({ id: 'other' }), [task])).toBeUndefined();
    expect(
      findScheduledTask(schedule(), [{ ...(task as object), status: 'Disabled' } as never]),
    ).toBeUndefined();
    expect(findScheduledTask(schedule({ kind: 'trigger' }), [task])).toBeUndefined();
  });

  it('says why it cannot run', () => {
    expect(runNowBlockedReason(schedule(), task, true)).toBeUndefined();
    expect(runNowBlockedReason(schedule({ kind: 'trigger' }), undefined, true)).toContain(
      'no manual run',
    );
    expect(runNowBlockedReason(schedule({ enabled: false }), task, true)).toBe(
      'The schedule is disabled',
    );
    expect(runNowBlockedReason(schedule(), task, false)).toBe('The scheduler could not be read');
    expect(runNowBlockedReason(schedule(), undefined, true)).toContain(
      'No scheduled task named "hb"',
    );
  });
});

describe('presentation helpers', () => {
  it('groups roles by department with untagged roles last', () => {
    const groups = groupRolesByDepartment(departmentOwnerChart().roles);
    expect(groups.map(g => g.department)).toEqual([
      'executive',
      'engineering',
      'marketing',
      'Unassigned',
    ]);
  });

  it('labels authority and envelopes', () => {
    const [owner, engineering, , contractor] = departmentOwnerChart().roles;
    expect(roleAuthorityLabel(owner!)).toBe('All categories');
    expect(roleAuthorityLabel(engineering!)).toBe('3 categories');
    expect(roleAuthorityLabel({ ...contractor!, grants: ['task.create'] })).toBe('1 category');
    expect(envelopeLabel(undefined)).toBe('No spend authority');
    expect(envelopeLabel({ unlimited: true })).toBe('Unlimited');
    expect(envelopeLabel({ unlimited: false, monthlyUsd: 412.5 })).toBe('$412.50/mo');
    expect(formatUsd(2500)).toBe('$2,500');
  });

  it('finds the escalation chain and positions', () => {
    const chart = departmentOwnerChart();
    expect(highlightedChain(chart, undefined)).toBeUndefined();
    expect(highlightedChain(chart, 'task.steer')).toBeUndefined();
    const chain = highlightedChain(chart, 'spend.approve')!;
    expect(chain.roles).toEqual(['engineering_lead', 'founder_owner']);
    expect(chainPosition(chain.roles, 'founder_owner')).toBe(2);
    expect(chainPosition(chain.roles, 'marketing_lead')).toBeUndefined();
  });

  it('formats relative times in both directions and rejects garbage', () => {
    const now = new Date('2026-11-05T08:00:00Z');
    expect(relativeTime('2026-11-05T07:59:30Z', now)).toBe('30s ago');
    expect(relativeTime('2026-11-05T06:00:00Z', now)).toBe('2h ago');
    expect(relativeTime('2026-11-05T08:10:00Z', now)).toBe('in 10m');
    expect(relativeTime('2026-11-02T08:00:00Z', now)).toBe('3d ago');
    expect(relativeTime(undefined, now)).toBeUndefined();
    expect(relativeTime('yesterday', now)).toBeUndefined();
  });
});

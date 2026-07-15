/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import type { DomainApproval } from '@agent-harbor/rest-client';
import {
  DomainApprovalVM,
  actionIsApproval,
  buildResolveRequest,
  decisionForAction,
} from './domain-approval-vm.js';

function approval(patch: Partial<DomainApproval> & Pick<DomainApproval, 'id'>): DomainApproval {
  return {
    id: patch.id,
    sessionId: patch.sessionId ?? 'session-1',
    requester: patch.requester ?? { uid: 1000, gid: 1000 },
    host: patch.host ?? 'api.example.com',
    cwd: patch.cwd ?? '/tmp',
    ...(patch.reason !== undefined ? { reason: patch.reason } : {}),
  };
}

describe('domain-approval-vm pure helpers', () => {
  it('maps actions to broker decisions', () => {
    expect(decisionForAction('approve')).toEqual({ action: 'allow' });
    expect(decisionForAction('approve-session')).toEqual({
      action: 'allow-persist',
      scope: 'session',
    });
    expect(decisionForAction('deny')).toEqual({ action: 'deny' });
  });

  it('classifies approval actions', () => {
    expect(actionIsApproval('approve')).toBe(true);
    expect(actionIsApproval('approve-session')).toBe(true);
    expect(actionIsApproval('deny')).toBe(false);
  });

  it('builds a resolve body with only the decision (no credential)', () => {
    const a = approval({ id: 1 });
    expect(buildResolveRequest(a, 'approve')).toEqual({ decision: { action: 'allow' } });
    expect(buildResolveRequest(a, 'approve-session')).toEqual({
      decision: { action: 'allow-persist', scope: 'session' },
    });
    expect(buildResolveRequest(a, 'deny')).toEqual({ decision: { action: 'deny' } });
  });
});

describe('DomainApprovalVM', () => {
  it('surfaces the host + reason and always allows submission when idle', () => {
    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1, host: 'cdn.example.net', reason: 'assets' })],
      resolveApproval: vi.fn(async () => true),
    });

    expect(vm.hasPending).toBe(true);
    expect(vm.getApproval(1)?.host).toBe('cdn.example.net');
    // No credential needed — every action is submittable when idle.
    expect(vm.canSubmit(1, 'approve')).toBe(true);
    expect(vm.canSubmit(1, 'approve-session')).toBe(true);
    expect(vm.canSubmit(1, 'deny')).toBe(true);
  });

  it('resolves and dismisses on approve (no credential in the body)', async () => {
    const resolveApproval = vi.fn(async () => true);
    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1 })],
      resolveApproval,
    });

    const ok = await vm.approve(1);

    expect(ok).toBe(true);
    expect(resolveApproval).toHaveBeenCalledWith('session-1', 1, {
      decision: { action: 'allow' },
    });
    expect(vm.hasPending).toBe(false);
  });

  it('posts approve-for-session and deny decisions', async () => {
    const resolveApproval = vi.fn(async () => true);
    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 2 }), approval({ id: 3 })],
      resolveApproval,
    });

    await vm.approveForSession(2);
    expect(resolveApproval).toHaveBeenCalledWith('session-1', 2, {
      decision: { action: 'allow-persist', scope: 'session' },
    });

    await vm.deny(3);
    expect(resolveApproval).toHaveBeenCalledWith('session-1', 3, {
      decision: { action: 'deny' },
    });
    expect(vm.hasPending).toBe(false);
  });

  it('preserves the request and reports an error when the resolver throws', async () => {
    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1 })],
      resolveApproval: vi.fn(async () => {
        throw new Error('boom');
      }),
    });

    const ok = await vm.approve(1);

    expect(ok).toBe(false);
    expect(vm.getSubmissionState(1)).toBe('error');
    expect(vm.getError(1)).toContain('boom');
    expect(vm.hasPending).toBe(true);
  });

  it('refreshes the pending list from the fetcher and drops stale transient state', async () => {
    const fetchApprovals = vi.fn(async () => [approval({ id: 2 })]);
    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1 })],
      fetchApprovals,
    });

    await vm.refresh();

    expect(fetchApprovals).toHaveBeenCalledWith('session-1');
    expect(vm.approvals.map(a => a.id)).toEqual([2]);
  });
});

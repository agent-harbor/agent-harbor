/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import type { SudoApproval } from '@agent-harbor/rest-client';
import {
  SudoApprovalVM,
  actionIsApproval,
  buildResolveRequest,
  decisionForAction,
} from './sudo-approval-vm.js';

function approval(patch: Partial<SudoApproval> & Pick<SudoApproval, 'id'>): SudoApproval {
  return {
    id: patch.id,
    sessionId: patch.sessionId ?? 'session-1',
    requester: patch.requester ?? { uid: 1000, gid: 1000 },
    command: patch.command ?? 'systemctl restart docker',
    cwd: patch.cwd ?? '/tmp',
    runAs: patch.runAs ?? 'root',
    armed: patch.armed ?? false,
    ...(patch.reason !== undefined ? { reason: patch.reason } : {}),
  };
}

describe('sudo-approval-vm pure helpers', () => {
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

  it('attaches the credential only for an approval on an unarmed request', () => {
    const unarmed = approval({ id: 1, armed: false });
    expect(buildResolveRequest(unarmed, 'approve', 'pw')).toEqual({
      decision: { action: 'allow' },
      credential: 'pw',
    });
    // Empty password → no credential field.
    expect(buildResolveRequest(unarmed, 'approve', '')).toEqual({
      decision: { action: 'allow' },
    });
    // Deny never carries a credential.
    expect(buildResolveRequest(unarmed, 'deny', 'pw')).toEqual({
      decision: { action: 'deny' },
    });
    // Already armed → no credential even with a typed password.
    const armed = approval({ id: 2, armed: true });
    expect(buildResolveRequest(armed, 'approve', 'pw')).toEqual({
      decision: { action: 'allow' },
    });
  });
});

describe('SudoApprovalVM', () => {
  it('gates approval submission on a password when unarmed', () => {
    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1, armed: false })],
      resolveApproval: vi.fn(async () => true),
    });

    expect(vm.requiresPassword(1)).toBe(true);
    expect(vm.canSubmit(1, 'approve')).toBe(false);
    // Deny is always submittable.
    expect(vm.canSubmit(1, 'deny')).toBe(true);

    vm.setPassword(1, 'pw');
    expect(vm.canSubmit(1, 'approve')).toBe(true);
  });

  it('resolves, dismisses, and scrubs the transient credential on approve', async () => {
    const resolveApproval = vi.fn(async () => true);
    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1, armed: false })],
      resolveApproval,
    });

    vm.setPassword(1, 'pw');
    const ok = await vm.approve(1);

    expect(ok).toBe(true);
    expect(resolveApproval).toHaveBeenCalledWith('session-1', 1, {
      decision: { action: 'allow' },
      credential: 'pw',
    });
    expect(vm.hasPending).toBe(false);
    expect(vm.getPassword(1)).toBe('');
  });

  it('posts a Deny decision with no credential', async () => {
    const resolveApproval = vi.fn(async () => true);
    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 4, armed: true })],
      resolveApproval,
    });

    const ok = await vm.deny(4);
    expect(ok).toBe(true);
    expect(resolveApproval).toHaveBeenCalledWith('session-1', 4, {
      decision: { action: 'deny' },
    });
  });

  it('preserves input and reports an error when the resolver throws', async () => {
    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1, armed: false })],
      resolveApproval: vi.fn(async () => {
        throw new Error('boom');
      }),
    });

    vm.setPassword(1, 'pw');
    const ok = await vm.approve(1);

    expect(ok).toBe(false);
    expect(vm.getSubmissionState(1)).toBe('error');
    expect(vm.getError(1)).toContain('boom');
    expect(vm.hasPending).toBe(true);
    expect(vm.getPassword(1)).toBe('pw');
  });

  it('refreshes the pending list from the fetcher and drops stale transient state', async () => {
    const fetchApprovals = vi.fn(async () => [approval({ id: 2, armed: false })]);
    const vm = new SudoApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 1, armed: false })],
      fetchApprovals,
    });

    vm.setPassword(1, 'stale');
    await vm.refresh();

    expect(fetchApprovals).toHaveBeenCalledWith('session-1');
    expect(vm.approvals.map(a => a.id)).toEqual([2]);
    // Transient password for the now-absent request 1 is dropped.
    expect(vm.getPassword(1)).toBe('');
  });
});

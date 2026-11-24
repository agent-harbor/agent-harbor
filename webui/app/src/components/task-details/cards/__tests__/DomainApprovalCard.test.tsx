/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EG1 verification tests for the WebUI egress (domain) broker approval dialog.
 *
 * These drive the REAL DomainApprovalVM through the REAL DomainApprovalCard
 * component (rendered in jsdom via @solidjs/testing-library) and assert that the
 * user's action produces the correct decision POST against the EG1
 * `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision` endpoint — exposed
 * through the rest-client's `resolveDomainApproval` wrapper — and that the
 * request is then dismissed. Unlike the sudo dialog there is NO password field
 * and NO credential in any decision.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import type {
  DomainApproval,
  ResolveDomainApprovalRequest,
  ResolveDomainApprovalResponse,
} from '@agent-harbor/rest-client';
import { DomainApprovalCard } from '@agent-harbor/webui-shared/components/task-details/cards/DomainApprovalCard';
import { DomainApprovalVM } from '@agent-harbor/webui-shared/viewmodel/domain-approval-vm';

interface RecordedDecision {
  sessionId: string;
  requestId: number;
  request: ResolveDomainApprovalRequest;
}

function makeResolverSpy(resolved = true): {
  calls: RecordedDecision[];
  resolveApproval: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Promise<boolean>;
} {
  const calls: RecordedDecision[] = [];
  const resolveApproval = vi.fn(
    async (
      sessionId: string,
      requestId: number,
      request: ResolveDomainApprovalRequest,
    ): Promise<boolean> => {
      calls.push({ sessionId, requestId, request });
      const response: ResolveDomainApprovalResponse = { id: requestId, resolved };
      return response.resolved;
    },
  );
  return { calls, resolveApproval };
}

function approval(overrides: Partial<DomainApproval> = {}): DomainApproval {
  return {
    id: 42,
    sessionId: 'session-1',
    requester: { uid: 1000, gid: 1000 },
    host: 'api.example.com',
    reason: 'fetch the SDK',
    cwd: '/srv/app',
    ...overrides,
  };
}

describe('EG1: WebUI domain approval dialog', () => {
  afterEach(() => cleanup());

  it('approving posts an Allow decision (no credential) and dismisses the request', async () => {
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval()],
      resolveApproval,
    });

    render(() => <DomainApprovalCard vm={vm} />);

    // The spec framing is rendered.
    const summary = screen.getByTestId('domain-approval-summary');
    expect(summary.textContent).toContain('api.example.com');
    expect(summary.textContent).toContain('fetch the SDK');

    // No password field — a domain grant needs no credential.
    expect(screen.queryByTestId('domain-approval-password')).toBeNull();

    const approveButton = screen.getByTestId('domain-approval-approve') as HTMLButtonElement;
    expect(approveButton.disabled).toBe(false);
    fireEvent.click(approveButton);

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-1',
      requestId: 42,
      request: { decision: { action: 'allow' } },
    });
    expect('credential' in calls[0]!.request).toBe(false);

    await waitFor(() => expect(vm.hasPending).toBe(false));
    await waitFor(() => expect(screen.queryByTestId('domain-approval-item')).toBeNull());
  });

  it('denying posts a Deny decision (no credential) and dismisses the request', async () => {
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new DomainApprovalVM({
      sessionId: 'session-9',
      initialApprovals: [approval({ id: 7 })],
      resolveApproval,
    });

    render(() => <DomainApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('domain-approval-deny'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'session-9',
      requestId: 7,
      request: { decision: { action: 'deny' } },
    });

    await waitFor(() => expect(vm.hasPending).toBe(false));
    await waitFor(() => expect(screen.queryByTestId('domain-approval-item')).toBeNull());
  });

  it('approve-for-session posts an AllowPersist{session} decision', async () => {
    const { calls, resolveApproval } = makeResolverSpy(true);

    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 5 })],
      resolveApproval,
    });

    render(() => <DomainApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('domain-approval-approve-session'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]!.request).toEqual({
      decision: { action: 'allow-persist', scope: 'session' },
    });
  });

  it('surfaces a resolver failure and keeps the request pending for retry', async () => {
    const resolveApproval = vi.fn(async () => {
      throw new Error('network down');
    });

    const vm = new DomainApprovalVM({
      sessionId: 'session-1',
      initialApprovals: [approval({ id: 3 })],
      resolveApproval,
    });

    render(() => <DomainApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('domain-approval-approve'));

    await waitFor(() =>
      expect(screen.getByTestId('domain-approval-error').textContent).toContain('network down'),
    );
    expect(vm.hasPending).toBe(true);
  });
});

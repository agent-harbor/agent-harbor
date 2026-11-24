/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * APR-AREQ2 auto-mount, end to end through the REAL `useApprovalRequests` hook
 * and the REAL `ApprovalRequestCard`, in the shape the task-details page mounts
 * them. Only the REST client is faked: a small in-memory server that answers
 * `listApprovalRequests` / `decideApprovalRequest` / `withdrawApprovalRequest`
 * with the validation the real routes apply (reject needs a reason; only a
 * text step is editable; a decided request leaves the pending list). Each test
 * asserts what the "server" recorded, not only what the card shows.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import { Show, type Accessor } from 'solid-js';

import type {
  ApprovalDecisionRecord,
  ApprovalDecisionRequest,
  ApprovalRequest,
} from '@agent-harbor/rest-client';
import { ApprovalRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/ApprovalRequestCard';
import { useApprovalRequests } from '../useApprovalRequests';
import type { apiClient } from '~/lib/api';

function approval(patch: Partial<ApprovalRequest> = {}): ApprovalRequest {
  const id = patch.id ?? '7';
  return {
    id,
    status: 'pending',
    category: 'publication.approve',
    step: {
      kind: 'message',
      summary: 'Send an enquiry to the counterparty',
      counterparty: 'counterparty-a@example.test',
      text: 'Hello, is the item still available?',
    },
    evidence: [{ kind: 'thread', label: 'Listing page' }],
    taskId: 'task-1',
    sessionId: 'session-1',
    createdAt: '2026-11-13T10:00:00.000Z',
    expiresAt: '2099-01-01T00:00:00.000Z',
    audit: [],
    links: {
      self: `/api/v1/approval-requests/${id}`,
      decision: `/api/v1/approval-requests/${id}/decision`,
      withdraw: `/api/v1/approval-requests/${id}/withdraw`,
    },
    ...patch,
  };
}

/** An in-memory stand-in for the approval REST routes. */
class FakeApprovalServer {
  readonly requests = new Map<string, ApprovalRequest>();
  readonly decisions: { id: string; body: ApprovalDecisionRequest }[] = [];
  readonly withdrawn: string[] = [];
  listCalls: { status?: string; sessionId?: string }[] = [];

  constructor(initial: ApprovalRequest[]) {
    for (const request of initial) this.requests.set(request.id, request);
  }

  readonly api = {
    listApprovalRequests: async (status?: string, sessionId?: string) => {
      this.listCalls.push({
        ...(status ? { status } : {}),
        ...(sessionId ? { sessionId } : {}),
      });
      const items = [...this.requests.values()].filter(r => !status || r.status === status);
      return { items, total: items.length };
    },
    decideApprovalRequest: async (id: string, body: ApprovalDecisionRequest) => {
      const request = this.requests.get(id);
      if (!request) throw new Error('not found');
      if (request.status !== 'pending')
        throw new Error(`Cannot decide approval request in '${request.status}' status`);
      if (body.decision === 'reject') {
        if (body.editedText !== undefined)
          throw new Error('editedText applies to an approval, not a rejection');
        if (!body.reason?.trim()) throw new Error('a rejection needs a reason');
      } else if (body.editedText !== undefined) {
        if (!request.step.text)
          throw new Error('only a step with text can be edited before it is approved');
        if (!body.editedText.trim()) throw new Error('editedText cannot be empty');
      }
      this.decisions.push({ id, body });
      const decision: ApprovalDecisionRecord = {
        outcome: body.decision === 'approve' ? 'approved' : 'rejected',
        decidedBy: 'local-user',
        decidedAt: '2026-11-13T10:01:00.000Z',
        edited: body.editedText !== undefined,
        ...(body.decision === 'approve'
          ? { approvedText: body.editedText ?? request.step.text }
          : {}),
        ...(body.reason ? { reason: body.reason.trim() } : {}),
      };
      const decided: ApprovalRequest = { ...request, status: 'completed', decision };
      this.requests.set(id, decided);
      return decided;
    },
    withdrawApprovalRequest: async (id: string) => {
      const request = this.requests.get(id);
      if (!request) throw new Error('not found');
      this.withdrawn.push(id);
      const withdrawn: ApprovalRequest = { ...request, status: 'withdrawn' };
      this.requests.set(id, withdrawn);
      return withdrawn;
    },
  } as unknown as typeof apiClient;
}

function Host(props: {
  server: FakeApprovalServer;
  taskId?: Accessor<string | undefined>;
  sessionId?: Accessor<string | undefined>;
  onReady?: (refresh: () => Promise<void>) => void;
}) {
  const approvals = useApprovalRequests({
    api: props.server.api,
    pollMs: 0,
    ...(props.taskId ? { taskId: props.taskId } : {}),
    ...(props.sessionId ? { sessionId: props.sessionId } : {}),
  });
  props.onReady?.(approvals.refresh);
  return (
    <Show when={approvals.hasPending()} fallback={<div data-testid="no-approval-card" />}>
      <div data-testid="approval-request-host">
        <ApprovalRequestCard
          vm={approvals.vm}
          revision={approvals.requests}
          onResolved={() => approvals.sync()}
        />
      </div>
    </Show>
  );
}

describe('APR-AREQ2: approval request inbox card host', () => {
  afterEach(() => cleanup());

  it('auto-mounts for a pending request and approves it as written', async () => {
    const server = new FakeApprovalServer([approval()]);
    render(() => <Host server={server} />);
    await screen.findByTestId('approval-request-item');
    expect(server.listCalls[0]).toEqual({ status: 'pending' });

    fireEvent.click(screen.getByTestId('approval-request-approve'));
    await screen.findByTestId('no-approval-card');
    expect(server.decisions).toEqual([{ id: '7', body: { decision: 'approve' } }]);
    expect(server.requests.get('7')?.decision).toMatchObject({
      outcome: 'approved',
      approvedText: 'Hello, is the item still available?',
      edited: false,
    });
  });

  it('edit-and-approve: the server records the person’s text as the approved, edited text', async () => {
    const server = new FakeApprovalServer([approval()]);
    render(() => <Host server={server} />);
    await screen.findByTestId('approval-request-item');

    fireEvent.click(screen.getByTestId('approval-request-edit'));
    fireEvent.input(screen.getByTestId('approval-request-edit-input'), {
      target: { value: 'Hello, is it still for sale?' },
    });
    fireEvent.click(screen.getByTestId('approval-request-approve-edited'));
    await screen.findByTestId('no-approval-card');

    expect(server.decisions).toEqual([
      { id: '7', body: { decision: 'approve', editedText: 'Hello, is it still for sale?' } },
    ]);
    expect(server.requests.get('7')?.decision).toMatchObject({
      outcome: 'approved',
      approvedText: 'Hello, is it still for sale?',
      edited: true,
    });
  });

  it('reject-with-reason: the server records the rejection and its reason', async () => {
    const server = new FakeApprovalServer([approval()]);
    render(() => <Host server={server} />);
    await screen.findByTestId('approval-request-item');

    fireEvent.click(screen.getByTestId('approval-request-reject'));
    fireEvent.input(screen.getByTestId('approval-request-reason-input'), {
      target: { value: 'wrong counterparty' },
    });
    fireEvent.click(screen.getByTestId('approval-request-reject-confirm'));
    await screen.findByTestId('no-approval-card');

    expect(server.decisions).toEqual([
      { id: '7', body: { decision: 'reject', reason: 'wrong counterparty' } },
    ]);
    expect(server.requests.get('7')?.decision).toMatchObject({
      outcome: 'rejected',
      reason: 'wrong counterparty',
    });
  });

  it('a request decided elsewhere makes the next decision fail visibly and leaves on refresh', async () => {
    const server = new FakeApprovalServer([approval()]);
    let refresh!: () => Promise<void>;
    render(() => <Host server={server} onReady={r => (refresh = r)} />);
    await screen.findByTestId('approval-request-item');

    server.requests.set('7', { ...approval(), status: 'completed' });
    fireEvent.click(screen.getByTestId('approval-request-approve'));
    await waitFor(() =>
      expect(screen.getByTestId('approval-request-error').textContent).toMatch(/Cannot decide/),
    );
    expect(server.decisions).toEqual([]);

    await refresh();
    await screen.findByTestId('no-approval-card');
  });

  it('cancelling a granted step withdraws it', async () => {
    const server = new FakeApprovalServer([
      approval({
        pendingGrant: {
          grantId: 'g1',
          capability: 'message_approved',
          runsAt: '2099-01-01T00:00:00.000Z',
        },
      }),
    ]);
    render(() => <Host server={server} />);
    await screen.findByTestId('approval-request-item');
    fireEvent.click(screen.getByTestId('approval-request-cancel-step'));
    await screen.findByTestId('no-approval-card');
    expect(server.withdrawn).toEqual(['7']);
    expect(server.decisions).toEqual([]);
  });

  it('shows only the focused task’s or session’s requests', async () => {
    // Request 3 carries no task id: it matches by its session alone.
    const withoutTask = approval({ id: '3', sessionId: 'session-3' });
    delete withoutTask.taskId;
    const server = new FakeApprovalServer([
      approval({ id: '1', taskId: 'task-1', sessionId: 'session-1' }),
      approval({ id: '2', taskId: 'task-2', sessionId: 'session-2' }),
      withoutTask,
    ]);
    render(() => <Host server={server} taskId={() => 'task-1'} sessionId={() => 'session-3'} />);
    await waitFor(() => expect(screen.getAllByTestId('approval-request-item').length).toBe(2));
    expect(
      screen.getAllByTestId('approval-request-item').map(e => e.getAttribute('data-request-id')),
    ).toEqual(['1', '3']);
  });
});

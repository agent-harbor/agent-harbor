/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * APR-AREQ2 acceptance tests for the WebUI "APPROVAL REQUIRED" card: the REAL
 * ApprovalRequestVM through the REAL ApprovalRequestCard (jsdom), mocking only
 * the REST boundary (the injected decider / withdrawer standing in for
 * `apiClient.decideApprovalRequest` / `withdrawApprovalRequest`).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor, within } from '@solidjs/testing-library';

import type { ApprovalDecisionRequest, ApprovalRequest } from '@agent-harbor/rest-client';
import { ApprovalRequestCard } from '@agent-harbor/webui-shared/components/task-details/cards/ApprovalRequestCard';
import { ApprovalRequestVM } from '@agent-harbor/webui-shared/viewmodel/approval-request-vm';

const NOW = Date.parse('2026-11-13T10:00:00.000Z');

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
      details: [{ label: 'reference', value: 'ref-123' }],
      amountMinor: 1250,
      currency: 'USD',
    },
    evidence: [
      {
        kind: 'thread',
        label: 'Listing page',
        reference: 'https://example.test/item/1',
        excerpt: 'Item listed as available',
      },
    ],
    requestedBy: 'agent:session-1',
    createdAt: '2026-11-13T09:58:00.000Z',
    expiresAt: '2026-11-13T11:05:00.000Z',
    audit: [],
    links: {
      self: `/api/v1/approval-requests/${id}`,
      decision: `/api/v1/approval-requests/${id}/decision`,
      withdraw: `/api/v1/approval-requests/${id}/withdraw`,
    },
    ...patch,
  };
}

interface Recorded {
  requestId: string;
  body: ApprovalDecisionRequest;
}

function mount(requests: ApprovalRequest[], failWith?: string) {
  const calls: Recorded[] = [];
  const decideRequest = vi.fn(async (requestId: string, body: ApprovalDecisionRequest) => {
    if (failWith) throw new Error(failWith);
    calls.push({ requestId, body });
    return {};
  });
  const withdrawRequest = vi.fn(async () => ({}));
  const vm = new ApprovalRequestVM({ initialRequests: requests, decideRequest, withdrawRequest });
  const onResolved = vi.fn();
  render(() => <ApprovalRequestCard vm={vm} onResolved={onResolved} now={() => NOW} />);
  return { vm, calls, withdrawRequest, onResolved };
}

describe('APR-AREQ2: APPROVAL REQUIRED card', () => {
  afterEach(() => cleanup());

  it('shows the step content, details, evidence, expiry and required category', () => {
    mount([approval()]);
    expect(screen.getByTestId('approval-request-label').textContent).toBe('APPROVAL REQUIRED');
    expect(screen.getByTestId('approval-request-kind').textContent).toBe('message');
    expect(screen.getByTestId('approval-request-category').textContent).toBe('publication.approve');
    expect(screen.getByTestId('approval-request-summary').textContent).toBe(
      'Send an enquiry to the counterparty',
    );
    expect(screen.getByTestId('approval-request-counterparty').textContent).toBe(
      'counterparty-a@example.test',
    );
    expect(screen.getByTestId('approval-request-text').textContent).toBe(
      'Hello, is the item still available?',
    );
    expect(screen.getByTestId('approval-request-amount').textContent).toBe('12.50 USD');
    expect(screen.getByTestId('approval-request-detail').textContent).toBe('ref-123');
    expect(screen.getByTestId('approval-request-expiry').textContent).toBe('Expires in 1h 5m');
    const evidence = screen.getByTestId('approval-request-evidence-item');
    expect(evidence.textContent).toContain('Listing page');
    expect(evidence.textContent).toContain('https://example.test/item/1');
    expect(evidence.textContent).toContain('Item listed as available');
    expect(screen.getByTestId('approval-request-requester').textContent).toContain(
      'agent:session-1',
    );
  });

  it('Approve posts a bare approval and resolves the card', async () => {
    const { calls, onResolved } = mount([approval()]);
    fireEvent.click(screen.getByTestId('approval-request-approve'));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith('7'));
    expect(calls).toEqual([{ requestId: '7', body: { decision: 'approve' } }]);
    expect(screen.queryByTestId('approval-request-item')).toBeNull();
    expect(screen.getByTestId('approval-request-empty')).toBeTruthy();
  });

  it('Edit and approve sends the edited text', async () => {
    const { calls, onResolved } = mount([approval()]);
    fireEvent.click(screen.getByTestId('approval-request-edit'));
    const input = screen.getByTestId('approval-request-edit-input') as HTMLTextAreaElement;
    expect(input.value).toBe('Hello, is the item still available?');
    fireEvent.input(input, { target: { value: 'Hello, is it still for sale?' } });
    fireEvent.click(screen.getByTestId('approval-request-approve-edited'));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith('7'));
    expect(calls).toEqual([
      { requestId: '7', body: { decision: 'approve', editedText: 'Hello, is it still for sale?' } },
    ]);
  });

  it('a step without text offers no edit action', () => {
    const base = approval();
    const { text: _text, ...step } = base.step;
    mount([approval({ step })]);
    expect(screen.queryByTestId('approval-request-text')).toBeNull();
    expect(screen.queryByTestId('approval-request-edit')).toBeNull();
    expect(screen.getByTestId('approval-request-approve')).toBeTruthy();
  });

  it('Reject needs a reason, then sends it', async () => {
    const { calls, onResolved } = mount([approval()]);
    fireEvent.click(screen.getByTestId('approval-request-reject'));
    fireEvent.click(screen.getByTestId('approval-request-reject-confirm'));
    expect(screen.getByTestId('approval-request-error').textContent).toMatch(/needs a reason/);
    expect(calls).toEqual([]);
    fireEvent.input(screen.getByTestId('approval-request-reason-input'), {
      target: { value: 'wrong counterparty' },
    });
    fireEvent.click(screen.getByTestId('approval-request-reject-confirm'));
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith('7'));
    expect(calls).toEqual([
      { requestId: '7', body: { decision: 'reject', reason: 'wrong counterparty' } },
    ]);
  });

  it('Back leaves the editor without deciding', () => {
    const { calls } = mount([approval()]);
    fireEvent.click(screen.getByTestId('approval-request-edit'));
    fireEvent.click(screen.getByTestId('approval-request-back'));
    expect(screen.getByTestId('approval-request-text')).toBeTruthy();
    expect(screen.getByTestId('approval-request-approve')).toBeTruthy();
    expect(calls).toEqual([]);
  });

  it("shows the server's refusal and keeps the card", async () => {
    const { onResolved } = mount(
      [approval()],
      'deciding this request needs the publication.approve grant',
    );
    fireEvent.click(screen.getByTestId('approval-request-approve'));
    await waitFor(() =>
      expect(screen.getByTestId('approval-request-error').textContent).toMatch(
        /needs the publication.approve grant/,
      ),
    );
    expect(screen.getByTestId('approval-request-item')).toBeTruthy();
    expect(onResolved).not.toHaveBeenCalled();
  });

  it('a granted step shows when it runs and only offers to cancel it', async () => {
    const { withdrawRequest, onResolved } = mount([
      approval({
        pendingGrant: {
          grantId: 'g1',
          capability: 'message_approved',
          runsAt: '2026-11-13T10:10:00.000Z',
        },
      }),
    ]);
    expect(screen.getByTestId('approval-request-label').textContent).toBe('STEP STARTING SOON');
    expect(screen.getByTestId('approval-request-runs-at').textContent).toContain(
      '2026-11-13T10:10:00.000Z',
    );
    expect(screen.queryByTestId('approval-request-approve')).toBeNull();
    expect(screen.queryByTestId('approval-request-reject')).toBeNull();
    fireEvent.click(
      within(screen.getByTestId('approval-request-actions')).getByTestId(
        'approval-request-cancel-step',
      ),
    );
    await waitFor(() => expect(onResolved).toHaveBeenCalledWith('7'));
    expect(withdrawRequest).toHaveBeenCalledWith('7');
  });

  it('marks a request past its expiry', () => {
    mount([approval({ expiresAt: '2026-11-13T09:00:00.000Z' })]);
    expect(screen.getByTestId('approval-request-expiry').textContent).toBe('Expired');
  });
});

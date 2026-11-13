/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import type { ApprovalDecisionRequest, ApprovalRequest } from '@agent-harbor/rest-client';
import {
  ApprovalRequestVM,
  formatAmount,
  formatTimeLeft,
  isEditableStep,
} from './approval-request-vm.js';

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
    evidence: [{ kind: 'thread', label: 'Listing page', reference: 'https://example.test/item/1' }],
    createdAt: '2026-11-13T10:00:00.000Z',
    expiresAt: '2026-11-13T12:00:00.000Z',
    audit: [],
    links: {
      self: `/api/v1/approval-requests/${id}`,
      decision: `/api/v1/approval-requests/${id}/decision`,
      withdraw: `/api/v1/approval-requests/${id}/withdraw`,
    },
    ...patch,
  };
}

function vmWith(requests: ApprovalRequest[], decide = vi.fn(async () => ({}))) {
  const withdraw = vi.fn(async () => ({}));
  const vm = new ApprovalRequestVM({
    initialRequests: requests,
    decideRequest: decide,
    withdrawRequest: withdraw,
  });
  return { vm, decide, withdraw };
}

describe('approval request helpers', () => {
  it('only a step with text is editable', () => {
    expect(isEditableStep(approval())).toBe(true);
    const { text: _text, ...bare } = approval().step;
    expect(isEditableStep(approval({ step: bare }))).toBe(false);
  });

  it('formats the time left and marks a passed expiry', () => {
    const now = Date.parse('2026-11-13T10:00:00.000Z');
    expect(formatTimeLeft('2026-11-13T12:05:00.000Z', now)).toBe('2h 5m');
    expect(formatTimeLeft('2026-11-13T10:04:10.000Z', now)).toBe('4m 10s');
    expect(formatTimeLeft('2026-11-13T10:00:30.000Z', now)).toBe('30s');
    expect(formatTimeLeft('2026-11-15T10:00:00.000Z', now)).toBe('2d');
    expect(formatTimeLeft('2026-11-13T09:59:00.000Z', now)).toBe('expired');
    expect(formatTimeLeft(undefined, now)).toBeUndefined();
    expect(formatTimeLeft('not a date', now)).toBeUndefined();
  });

  it('formats amounts in minor units', () => {
    expect(formatAmount(1250, 'USD')).toBe('12.50 USD');
    expect(formatAmount(5)).toBe('0.05');
    expect(formatAmount(undefined, 'USD')).toBeUndefined();
  });
});

describe('ApprovalRequestVM decisions', () => {
  it('approve posts a bare approval and drops the request', async () => {
    const { vm, decide } = vmWith([approval()]);
    expect(await vm.approve('7')).toBe(true);
    expect(decide).toHaveBeenCalledWith('7', { decision: 'approve' });
    expect(vm.hasPending).toBe(false);
  });

  it('edit-and-approve posts the edited text; unchanged text is a plain approval', async () => {
    const { vm, decide } = vmWith([approval()]);
    expect(vm.beginEdit('7')).toBe(true);
    expect(vm.getMode('7')).toBe('editing');
    expect(vm.getEditText('7')).toBe('Hello, is the item still available?');
    vm.setEditText('7', 'Hello, is it still for sale?');
    expect(await vm.approveEdited('7')).toBe(true);
    expect(decide).toHaveBeenCalledWith('7', {
      decision: 'approve',
      editedText: 'Hello, is it still for sale?',
    } satisfies ApprovalDecisionRequest);

    const second = vmWith([approval({ id: '8' })]);
    second.vm.beginEdit('8');
    await second.vm.approveEdited('8');
    expect(second.decide).toHaveBeenCalledWith('8', { decision: 'approve' });
  });

  it('refuses to edit a step without text and an empty edit, sending nothing', async () => {
    const { text: _text, ...bare } = approval().step;
    const noText = vmWith([approval({ step: bare })]);
    expect(noText.vm.beginEdit('7')).toBe(false);

    const { vm, decide } = vmWith([approval()]);
    vm.beginEdit('7');
    vm.setEditText('7', '   ');
    expect(await vm.approveEdited('7')).toBe(false);
    expect(vm.getError('7')).toMatch(/cannot be empty/);
    expect(decide).not.toHaveBeenCalled();
    expect(vm.hasPending).toBe(true);
  });

  it('reject needs a reason and posts it trimmed', async () => {
    const { vm, decide } = vmWith([approval()]);
    vm.beginReject('7');
    expect(await vm.reject('7')).toBe(false);
    expect(vm.getError('7')).toMatch(/needs a reason/);
    expect(decide).not.toHaveBeenCalled();
    vm.setReason('7', '  wrong counterparty  ');
    expect(await vm.reject('7')).toBe(true);
    expect(decide).toHaveBeenCalledWith('7', { decision: 'reject', reason: 'wrong counterparty' });
    expect(vm.hasPending).toBe(false);
  });

  it('keeps the card and what was typed when the server refuses', async () => {
    const decide = vi.fn(async () => {
      throw new Error('deciding this request needs the publication.approve grant');
    });
    const { vm } = vmWith([approval()], decide);
    vm.beginReject('7');
    vm.setReason('7', 'no');
    expect(await vm.reject('7')).toBe(false);
    expect(vm.getError('7')).toMatch(/needs the publication.approve grant/);
    expect(vm.getReason('7')).toBe('no');
    expect(vm.isSubmitting('7')).toBe(false);
    expect(vm.hasPending).toBe(true);
  });

  it('does not submit twice while a decision is in flight', async () => {
    let release!: () => void;
    const decide = vi.fn(
      () =>
        new Promise<unknown>(resolve => {
          release = () => resolve({});
        }),
    );
    const { vm } = vmWith([approval()], decide);
    const first = vm.approve('7');
    expect(vm.isSubmitting('7')).toBe(true);
    expect(await vm.approve('7')).toBe(false);
    release();
    expect(await first).toBe(true);
    expect(decide).toHaveBeenCalledTimes(1);
  });

  it('a granted step in its cancel window can only be cancelled', async () => {
    const granted = approval({
      pendingGrant: {
        grantId: 'g1',
        capability: 'message_approved',
        runsAt: '2026-11-13T10:10:00.000Z',
      },
    });
    const { vm, decide, withdraw } = vmWith([granted]);
    expect(await vm.approve('7')).toBe(false);
    expect(vm.beginEdit('7')).toBe(false);
    expect(vm.beginReject('7')).toBe(false);
    expect(decide).not.toHaveBeenCalled();
    expect(await vm.cancelGrant('7')).toBe(true);
    expect(withdraw).toHaveBeenCalledWith('7');
    expect(vm.hasPending).toBe(false);
  });

  it('refresh keeps pending requests, keeps drafts and node identity, drops the gone', async () => {
    const first = approval();
    let items = [first, approval({ id: '9', createdAt: '2026-11-13T10:05:00.000Z' })];
    const vm = new ApprovalRequestVM({ fetchRequests: async () => items });
    await vm.refresh();
    vm.beginReject('7');
    vm.setReason('7', 'draft');
    const before = vm.getRequest('7');
    items = [
      JSON.parse(JSON.stringify(first)) as ApprovalRequest,
      approval({ id: '9', status: 'completed', createdAt: '2026-11-13T10:05:00.000Z' }),
    ];
    await vm.refresh();
    expect(vm.requests.map(r => r.id)).toEqual(['7']);
    expect(vm.getRequest('7')).toBe(before);
    expect(vm.getReason('7')).toBe('draft');
  });
});

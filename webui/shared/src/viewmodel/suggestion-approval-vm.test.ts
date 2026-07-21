/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';

import type { Suggestion } from '@agent-harbor/rest-client';
import { SuggestionApprovalVM } from './suggestion-approval-vm.js';

function suggestion(patch: Partial<Suggestion> & Pick<Suggestion, 'id'>): Suggestion {
  return {
    id: patch.id,
    sessionId: patch.sessionId ?? 'session-1',
    suggesterId: patch.suggesterId ?? 'user-42',
    suggesterKind: patch.suggesterKind ?? 'collaborator',
    suggesterDisplay: patch.suggesterDisplay ?? 'Grace Hopper',
    body: patch.body ?? 'Please run the migration',
    status: patch.status ?? 'pending',
    createdAt: patch.createdAt ?? 1_700_000_000,
    ...(patch.category !== undefined ? { category: patch.category } : {}),
    ...(patch.editedBody !== undefined ? { editedBody: patch.editedBody } : {}),
  };
}

describe('SuggestionApprovalVM', () => {
  it('approves verbatim with no editedBody and drops the proposal', async () => {
    const approve = vi.fn(async () => true);
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion({ id: 'a' })],
      approveSuggestion: approve,
      dismissSuggestion: vi.fn(async () => true),
    });

    expect(vm.pendingCount).toBe(1);
    await expect(vm.approve('a')).resolves.toBe(true);
    expect(approve).toHaveBeenCalledWith('session-1', 'a', {});
    expect(vm.hasPending).toBe(false);
  });

  it('edit-and-approve seeds the composer from the body and sends the edited text + approver name', async () => {
    const approve = vi.fn(async () => true);
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      approverName: 'Ada',
      initialSuggestions: [suggestion({ id: 'b', body: 'original' })],
      approveSuggestion: approve,
      dismissSuggestion: vi.fn(async () => true),
    });

    vm.startEditing('b');
    expect(vm.isEditing('b')).toBe(true);
    expect(vm.getEditBody('b')).toBe('original');

    vm.setEditBody('b', 'edited text');
    await vm.approveEdited('b');
    expect(approve).toHaveBeenCalledWith('session-1', 'b', {
      editedBody: 'edited text',
      approverName: 'Ada',
    });
  });

  it('dismiss sends the optional reason and never touches the approve resolver', async () => {
    const approve = vi.fn(async () => true);
    const dismiss = vi.fn(async () => true);
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion({ id: 'c' })],
      approveSuggestion: approve,
      dismissSuggestion: dismiss,
    });

    vm.startDismissing('c');
    vm.setReason('c', 'out of scope');
    await vm.dismiss('c');
    expect(dismiss).toHaveBeenCalledWith('session-1', 'c', { reason: 'out of scope' });
    expect(approve).not.toHaveBeenCalled();
    expect(vm.hasPending).toBe(false);
  });

  it('an empty reason dismisses with no reason key', async () => {
    const dismiss = vi.fn(async () => true);
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion({ id: 'd' })],
      approveSuggestion: vi.fn(async () => true),
      dismissSuggestion: dismiss,
    });
    await vm.dismiss('d');
    expect(dismiss).toHaveBeenCalledWith('session-1', 'd', {});
  });

  it('keeps the proposal pending and records the error when a resolver throws', async () => {
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion({ id: 'e' })],
      approveSuggestion: vi.fn(async () => {
        throw new Error('boom');
      }),
      dismissSuggestion: vi.fn(async () => true),
    });
    await expect(vm.approve('e')).resolves.toBe(false);
    expect(vm.getError('e')).toBe('boom');
    expect(vm.hasPending).toBe(true);
    expect(vm.getSubmissionState('e')).toBe('error');
  });

  it('refresh() pulls the queue from the fetcher and setSuggestions prunes transient state', async () => {
    const fetcher = vi.fn(async () => [suggestion({ id: 'x' }), suggestion({ id: 'y' })]);
    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      fetchSuggestions: fetcher,
      approveSuggestion: vi.fn(async () => true),
      dismissSuggestion: vi.fn(async () => true),
    });
    await vm.refresh();
    expect(vm.pendingCount).toBe(2);

    vm.setReason('x', 'draft reason');
    // A later poll that drops 'x' clears its transient reason draft.
    vm.setSuggestions([suggestion({ id: 'y' })]);
    expect(vm.pendingCount).toBe(1);
    expect(vm.getReason('x')).toBe('');
  });
});

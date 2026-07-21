/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M9 (Moderated Driving) acceptance tests for the WebUI bespoke
 * approver surface — the `SuggestionCard`.
 *
 * These drive the REAL SuggestionVM through the REAL SuggestionCard component
 * (rendered in jsdom via @solidjs/testing-library) and assert the M9 approver
 * behaviors, mocking only the REST boundary (the injected approver / dismisser
 * that stand in for `apiClient.approveSuggestion` / `apiClient.dismissSuggestion`):
 *
 *   - a pending suggestion renders with its attribution + body + actions
 *   - Approve calls the approver verbatim (no editedBody) and removes the card
 *   - Edit → Approve edit delivers the modified text (editedBody)
 *   - Dismiss calls the dismisser and removes the card
 *   - the pending-count badge reflects the number of pending suggestions
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor, within } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';

import type { Suggestion } from '@agent-harbor/rest-client';
import { SuggestionCard } from '../SuggestionCard';
import { SuggestionVM } from '~/viewmodel/suggestion-vm';

function suggestion(overrides: Partial<Suggestion> = {}): Suggestion {
  return {
    id: 'sug-1',
    sessionId: 'sess-1',
    suggesterId: 'user-bob',
    suggesterKind: 'guest',
    suggesterDisplay: 'Bob',
    body: 'Please add a test for the empty-input case.',
    status: 'pending',
    createdAt: 1_700_000_000,
    ...overrides,
  };
}

interface RecordedApprove {
  sessionId: string;
  suggestionId: string;
  editedBody: string | undefined;
}
interface RecordedDismiss {
  sessionId: string;
  suggestionId: string;
  reason: string | undefined;
}

function makeApproverSpy(): {
  calls: RecordedApprove[];
  approveSuggestion: (
    sessionId: string,
    suggestionId: string,
    editedBody: string | undefined,
  ) => Promise<Suggestion>;
} {
  const calls: RecordedApprove[] = [];
  const approveSuggestion = vi.fn(
    async (
      sessionId: string,
      suggestionId: string,
      editedBody: string | undefined,
    ): Promise<Suggestion> => {
      calls.push({ sessionId, suggestionId, editedBody });
      return suggestion({ id: suggestionId, status: 'approved' });
    },
  );
  return { calls, approveSuggestion };
}

function makeDismisserSpy(): {
  calls: RecordedDismiss[];
  dismissSuggestion: (
    sessionId: string,
    suggestionId: string,
    reason: string | undefined,
  ) => Promise<Suggestion>;
} {
  const calls: RecordedDismiss[] = [];
  const dismissSuggestion = vi.fn(
    async (
      sessionId: string,
      suggestionId: string,
      reason: string | undefined,
    ): Promise<Suggestion> => {
      calls.push({ sessionId, suggestionId, reason });
      return suggestion({ id: suggestionId, status: 'dismissed' });
    },
  );
  return { calls, dismissSuggestion };
}

describe('Session-Sharing M9: SuggestionCard approver surface', () => {
  afterEach(() => cleanup());

  it('renders a pending suggestion with attribution, body, and approve/edit/dismiss actions', () => {
    const vm = new SuggestionVM({
      sessionId: 'sess-1',
      initialSuggestions: [suggestion({ id: 'sug-a', suggesterDisplay: 'Bob' })],
    });

    render(() => <SuggestionCard vm={vm} />);

    const item = screen.getByTestId('suggestion-item');
    expect(item.getAttribute('data-suggestion-id')).toBe('sug-a');
    expect(within(item).getByTestId('suggestion-label').textContent).toContain('SUGGESTION');
    expect(within(item).getByTestId('suggestion-suggester').textContent).toContain('Bob');
    expect(within(item).getByTestId('suggestion-body').textContent).toContain('empty-input case');
    expect(within(item).getByTestId('suggestion-approve')).toBeTruthy();
    expect(within(item).getByTestId('suggestion-edit')).toBeTruthy();
    expect(within(item).getByTestId('suggestion-dismiss')).toBeTruthy();
  });

  it('the pending-count badge reflects the number of pending suggestions', () => {
    const vm = new SuggestionVM({
      sessionId: 'sess-1',
      initialSuggestions: [
        suggestion({ id: 'sug-1' }),
        suggestion({ id: 'sug-2' }),
        // A resolved one must NOT count toward the pending badge.
        suggestion({ id: 'sug-3', status: 'approved' }),
      ],
    });

    render(() => <SuggestionCard vm={vm} />);

    expect(screen.getByTestId('suggestion-pending-badge').textContent).toBe('2');
    expect(vm.pendingCount).toBe(2);
    // Only the two pending items render.
    expect(screen.getAllByTestId('suggestion-item').length).toBe(2);
  });

  it('Approve delivers the proposal verbatim (no editedBody) and removes the card', async () => {
    const { calls, approveSuggestion } = makeApproverSpy();
    const vm = new SuggestionVM({
      sessionId: 'sess-1',
      initialSuggestions: [suggestion({ id: 'sug-approve' })],
      approveSuggestion,
    });
    const onResolved = vi.fn();

    render(() => <SuggestionCard vm={vm} onResolved={onResolved} />);

    fireEvent.click(screen.getByTestId('suggestion-approve'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'sess-1',
      suggestionId: 'sug-approve',
      editedBody: undefined,
    });
    await waitFor(() => expect(screen.queryByTestId('suggestion-item')).toBeNull());
    expect(onResolved).toHaveBeenCalledWith('sug-approve');
    expect(vm.hasPending).toBe(false);
  });

  it('Edit → Approve edit delivers the modified text as editedBody', async () => {
    const { calls, approveSuggestion } = makeApproverSpy();
    const vm = new SuggestionVM({
      sessionId: 'sess-1',
      initialSuggestions: [suggestion({ id: 'sug-edit', body: 'original text' })],
      approveSuggestion,
    });

    render(() => <SuggestionCard vm={vm} />);

    // Enter edit mode; the buffer seeds with the original body.
    fireEvent.click(screen.getByTestId('suggestion-edit'));
    const editor = (await screen.findByTestId('suggestion-edit-input')) as HTMLTextAreaElement;
    expect(editor.value).toBe('original text');

    // Modify and approve the edit.
    fireEvent.input(editor, { target: { value: 'edited and approved text' } });
    fireEvent.click(screen.getByTestId('suggestion-approve-edit'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'sess-1',
      suggestionId: 'sug-edit',
      editedBody: 'edited and approved text',
    });
    await waitFor(() => expect(screen.queryByTestId('suggestion-item')).toBeNull());
  });

  it('Dismiss resolves the proposal without delivering and removes the card', async () => {
    const { calls, dismissSuggestion } = makeDismisserSpy();
    const vm = new SuggestionVM({
      sessionId: 'sess-1',
      initialSuggestions: [suggestion({ id: 'sug-dismiss' })],
      dismissSuggestion,
    });

    render(() => <SuggestionCard vm={vm} />);

    fireEvent.click(screen.getByTestId('suggestion-dismiss'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'sess-1',
      suggestionId: 'sug-dismiss',
      reason: undefined,
    });
    await waitFor(() => expect(screen.queryByTestId('suggestion-item')).toBeNull());
    expect(vm.hasPending).toBe(false);
  });

  it('re-reads the poll-driven revision to render newly-arrived proposals in place', async () => {
    const vm = new SuggestionVM({ sessionId: 'sess-1', initialSuggestions: [] });
    const [revision, setRevision] = createSignal(0);

    render(() => <SuggestionCard vm={vm} revision={revision} />);
    expect(screen.getByTestId('suggestion-empty')).toBeTruthy();

    // Backend poll adds a proposal; the host bumps the revision signal.
    vm.setSuggestions([suggestion({ id: 'sug-late' })]);
    setRevision(r => r + 1);

    const item = await screen.findByTestId('suggestion-item');
    expect(item.getAttribute('data-suggestion-id')).toBe('sug-late');
  });
});

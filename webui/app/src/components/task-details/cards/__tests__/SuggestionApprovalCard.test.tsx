/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M9 verification for the bespoke WebUI moderated-driving
 * approver surface.
 *
 * These drive the REAL SuggestionApprovalVM through the REAL
 * SuggestionApprovalCard component (rendered in jsdom via
 * @solidjs/testing-library) and assert that the approver's action produces the
 * correct call against the M9 REST surface — `approveSuggestion` /
 * `dismissSuggestion` — with the right arguments (edit-and-approve sends
 * `editedBody`; dismiss sends the optional `reason`) and that the proposal is
 * then dismissed from the queue.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import type { Suggestion } from '@agent-harbor/rest-client';
import { SuggestionApprovalCard } from '../SuggestionApprovalCard';
import { SuggestionApprovalVM } from '~/viewmodel/suggestion-approval-vm';

interface RecordedApprove {
  sessionId: string;
  suggestionId: string;
  options: { editedBody?: string; approverName?: string };
}
interface RecordedDismiss {
  sessionId: string;
  suggestionId: string;
  options: { reason?: string };
}

function suggestion(overrides: Partial<Suggestion> = {}): Suggestion {
  return {
    id: 'sug-1',
    sessionId: 'session-1',
    suggesterId: 'user-42',
    suggesterKind: 'collaborator',
    suggesterDisplay: 'Grace Hopper',
    body: 'Please run the migration',
    status: 'pending',
    createdAt: 1_700_000_000,
    ...overrides,
  };
}

describe('M9: WebUI moderated-driving approval card', () => {
  afterEach(() => cleanup());

  it('renders the suggester attribution + proposed body, and Approve delivers verbatim', async () => {
    const approveCalls: RecordedApprove[] = [];
    const approveSuggestion = vi.fn(
      async (sessionId: string, suggestionId: string, options: RecordedApprove['options']) => {
        approveCalls.push({ sessionId, suggestionId, options });
        return true;
      },
    );

    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion()],
      approveSuggestion,
      dismissSuggestion: vi.fn(async () => true),
    });

    render(() => <SuggestionApprovalCard vm={vm} />);

    expect(screen.getByTestId('suggestion-approval-attribution').textContent).toContain(
      'Grace Hopper',
    );
    expect(screen.getByTestId('suggestion-approval-body').textContent).toContain(
      'Please run the migration',
    );

    fireEvent.click(screen.getByTestId('suggestion-approval-approve'));

    await waitFor(() => expect(approveCalls.length).toBe(1));
    // A verbatim approve carries no editedBody.
    expect(approveCalls[0]).toEqual({
      sessionId: 'session-1',
      suggestionId: 'sug-1',
      options: {},
    });

    await waitFor(() => expect(vm.hasPending).toBe(false));
    await waitFor(() => expect(screen.queryByTestId('suggestion-approval-item')).toBeNull());
  });

  it('edit-and-approve opens an editable body and delivers editedBody + approverName', async () => {
    const approveCalls: RecordedApprove[] = [];
    const approveSuggestion = vi.fn(
      async (sessionId: string, suggestionId: string, options: RecordedApprove['options']) => {
        approveCalls.push({ sessionId, suggestionId, options });
        return true;
      },
    );

    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      approverName: 'Ada',
      initialSuggestions: [suggestion({ id: 'sug-5' })],
      approveSuggestion,
      dismissSuggestion: vi.fn(async () => true),
    });

    render(() => <SuggestionApprovalCard vm={vm} />);

    // No edit composer until the approver opts into edit-and-approve.
    expect(screen.queryByTestId('suggestion-approval-edit-input')).toBeNull();

    fireEvent.click(screen.getByTestId('suggestion-approval-edit'));

    // The composer is seeded with the proposed body.
    const editor = (await screen.findByTestId(
      'suggestion-approval-edit-input',
    )) as HTMLTextAreaElement;
    expect(editor.value).toBe('Please run the migration');

    fireEvent.input(editor, { target: { value: 'Run the migration as a dry run first' } });
    fireEvent.click(screen.getByTestId('suggestion-approval-approve-edited'));

    await waitFor(() => expect(approveCalls.length).toBe(1));
    expect(approveCalls[0]).toEqual({
      sessionId: 'session-1',
      suggestionId: 'sug-5',
      options: { editedBody: 'Run the migration as a dry run first', approverName: 'Ada' },
    });

    await waitFor(() => expect(vm.hasPending).toBe(false));
  });

  it('dismiss opens an optional reason composer and never delivers', async () => {
    const dismissCalls: RecordedDismiss[] = [];
    const approveSuggestion = vi.fn(async () => true);
    const dismissSuggestion = vi.fn(
      async (sessionId: string, suggestionId: string, options: RecordedDismiss['options']) => {
        dismissCalls.push({ sessionId, suggestionId, options });
        return true;
      },
    );

    const vm = new SuggestionApprovalVM({
      sessionId: 'session-9',
      initialSuggestions: [suggestion({ id: 'sug-7' })],
      approveSuggestion,
      dismissSuggestion,
    });

    render(() => <SuggestionApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('suggestion-approval-dismiss'));

    const reasonInput = (await screen.findByTestId(
      'suggestion-approval-reason-input',
    )) as HTMLInputElement;
    fireEvent.input(reasonInput, { target: { value: 'out of scope' } });
    fireEvent.click(screen.getByTestId('suggestion-approval-dismiss-confirm'));

    await waitFor(() => expect(dismissCalls.length).toBe(1));
    expect(dismissCalls[0]).toEqual({
      sessionId: 'session-9',
      suggestionId: 'sug-7',
      options: { reason: 'out of scope' },
    });
    // The approve resolver was never touched — a dismiss never delivers.
    expect(approveSuggestion).not.toHaveBeenCalled();

    await waitFor(() => expect(vm.hasPending).toBe(false));
  });

  it('surfaces an approve failure and keeps the proposal pending for retry', async () => {
    const approveSuggestion = vi.fn(async () => {
      throw new Error('agent unreachable');
    });

    const vm = new SuggestionApprovalVM({
      sessionId: 'session-1',
      initialSuggestions: [suggestion({ id: 'sug-3' })],
      approveSuggestion,
      dismissSuggestion: vi.fn(async () => true),
    });

    render(() => <SuggestionApprovalCard vm={vm} />);

    fireEvent.click(screen.getByTestId('suggestion-approval-approve'));

    await waitFor(() =>
      expect(screen.getByTestId('suggestion-approval-error').textContent).toContain(
        'agent unreachable',
      ),
    );
    expect(vm.hasPending).toBe(true);
  });
});

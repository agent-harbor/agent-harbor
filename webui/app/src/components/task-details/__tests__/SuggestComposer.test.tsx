/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Sharing M9 (Moderated Driving) acceptance tests for the WebUI
 * suggest-mode composer — the `SuggestComposer`.
 *
 * These drive the REAL SuggestionVM through the REAL SuggestComposer component,
 * mocking only the REST boundary (the injected submitter that stands in for
 * `apiClient.submitSuggestion`):
 *
 *   - submitting posts the proposal input to the submitter
 *   - a held proposal shows the "awaiting approval" confirmation
 *   - an auto-approved proposal shows the "delivered" confirmation
 *   - the empty input is not submitted
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

import type {
  Suggestion,
  SubmitSuggestionRequest,
  SubmitSuggestionResponse,
} from '@agent-harbor/rest-client';
import { SuggestComposer } from '@agent-harbor/webui-shared/components/task-details/SuggestComposer';
import { SuggestionVM } from '@agent-harbor/webui-shared/viewmodel/suggestion-vm';

function submitResponse(autoApproved: boolean, input: string): SubmitSuggestionResponse {
  const suggestion: Suggestion = {
    id: 'sug-new',
    sessionId: 'sess-1',
    suggesterId: 'user-bob',
    suggesterKind: 'guest',
    suggesterDisplay: 'Bob',
    body: input,
    status: autoApproved ? 'approved' : 'pending',
    createdAt: 1_700_000_000,
  };
  return { suggestion, autoApproved };
}

describe('Session-Sharing M9: SuggestComposer', () => {
  afterEach(() => cleanup());

  it('submits the proposal input to the submitter and shows the held confirmation', async () => {
    const calls: Array<{ sessionId: string; body: SubmitSuggestionRequest }> = [];
    const submitSuggestion = vi.fn(
      async (
        sessionId: string,
        body: SubmitSuggestionRequest,
      ): Promise<SubmitSuggestionResponse> => {
        calls.push({ sessionId, body });
        return submitResponse(false, body.input);
      },
    );
    const vm = new SuggestionVM({ sessionId: 'sess-1', submitSuggestion });
    const onSubmitted = vi.fn();

    render(() => <SuggestComposer vm={vm} onSubmitted={onSubmitted} />);

    const input = screen.getByTestId('suggest-composer-input') as HTMLTextAreaElement;
    fireEvent.input(input, { target: { value: 'refactor the parser' } });
    fireEvent.click(screen.getByTestId('suggest-composer-submit'));

    await waitFor(() => expect(calls.length).toBe(1));
    expect(calls[0]).toEqual({
      sessionId: 'sess-1',
      body: { input: 'refactor the parser' },
    });
    // Held (not auto-approved) → awaiting-approval confirmation; input cleared.
    expect(await screen.findByTestId('suggest-composer-held')).toBeTruthy();
    expect((screen.getByTestId('suggest-composer-input') as HTMLTextAreaElement).value).toBe('');
    expect(onSubmitted).toHaveBeenCalledWith(false);
  });

  it('shows the delivered confirmation when the proposal auto-approves on submit', async () => {
    const submitSuggestion = vi.fn(
      async (
        _sessionId: string,
        body: SubmitSuggestionRequest,
      ): Promise<SubmitSuggestionResponse> => submitResponse(true, body.input),
    );
    const vm = new SuggestionVM({ sessionId: 'sess-1', submitSuggestion });
    const onSubmitted = vi.fn();

    render(() => <SuggestComposer vm={vm} onSubmitted={onSubmitted} />);

    fireEvent.input(screen.getByTestId('suggest-composer-input'), {
      target: { value: 'trusted proposal' },
    });
    fireEvent.click(screen.getByTestId('suggest-composer-submit'));

    expect(await screen.findByTestId('suggest-composer-delivered')).toBeTruthy();
    expect(onSubmitted).toHaveBeenCalledWith(true);
  });

  it('does not submit an empty proposal', () => {
    const submitSuggestion = vi.fn(
      async (
        _sessionId: string,
        body: SubmitSuggestionRequest,
      ): Promise<SubmitSuggestionResponse> => submitResponse(false, body.input),
    );
    const vm = new SuggestionVM({ sessionId: 'sess-1', submitSuggestion });

    render(() => <SuggestComposer vm={vm} />);

    const submit = screen.getByTestId('suggest-composer-submit') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    expect(submitSuggestion).not.toHaveBeenCalled();
  });
});

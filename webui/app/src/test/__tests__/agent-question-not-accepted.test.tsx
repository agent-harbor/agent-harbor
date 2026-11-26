/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AQA-AREQ3: an answer the server takes but does not deliver
 * (`200 { accepted: false, reason, message }`, e.g. a native TUI session whose
 * recorder could not take it) is a failure on the AGENT QUESTION card: the
 * server's message shows, the card stays answerable, and nothing reads as
 * sent. The card is wired to the real rest-client `answerQuestion`; only its
 * `fetch` is a fake (no server in this suite).
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ApiClient } from '@agent-harbor/rest-client';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';

afterEach(() => cleanup());

function client(body: unknown) {
  const fetch = vi.fn(
    async () =>
      new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      }),
  );
  return {
    api: new ApiClient({ baseUrl: 'http://example.test/api/v1', fetch: fetch as never }),
    fetch,
  };
}

describe('an AGENT QUESTION answer the server did not accept', () => {
  it("shows the server's message and keeps the card answerable", async () => {
    const { api, fetch } = client({
      accepted: false,
      reason: 'answer_not_recognized',
      message: 'The recorder could not find that option on the screen.',
    });
    render(() => (
      <AgentQuestionCard
        request="sess-1:native-question:1"
        kind="confirmation"
        prompt="Do you want to proceed?"
        timestamp="10:00"
        onSubmit={answer => api.answerQuestion('sess-1', 'sess-1:native-question:1', answer)}
      />
    ));
    const approve = await screen.findByRole('button', { name: /approve|yes|confirm/i });
    fireEvent.click(approve);
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(1));
    expect((await screen.findByRole('alert')).textContent).toContain(
      'The recorder could not find that option on the screen.',
    );
    // Still answerable: the same control can be used again.
    expect(
      (screen.getByRole('button', { name: /approve|yes|confirm/i }) as HTMLButtonElement).disabled,
    ).toBe(false);
  });
});

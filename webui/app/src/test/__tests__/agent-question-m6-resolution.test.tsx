/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * R12 regressions run the real timeline adapter, derivation and card in jsdom.
 * Only SSE transport is substituted: deterministic events replace a live server.
 */
import { mkdirSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomUUID } from 'node:crypto';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import { ActivityTimeline as SharedActivityTimeline } from '@agent-harbor/webui-shared/components/task-details/ActivityTimeline';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { createSignal } from 'solid-js';
import { ActivityTimeline } from '~/components/task-details/ActivityTimeline';
import type { SessionEvent, SessionStatus } from '~/lib/api';

const question = (request = 'q1', timestamp = 100): SessionEvent => ({
  type: 'agent_question',
  request,
  timestamp,
  kind: 'single_choice',
  prompt: `Choose ${request}`,
  options: [
    { id: 'a', label: 'Alpha' },
    { id: 'b', label: 'Beta' },
  ],
});
// Exercise the SSE wire boundary: the client's SessionEvent union currently
// omits session_resumed (tracked separately), but JSON decoding forwards it.
const resumed: SessionEvent = JSON.parse(
  '{"type":"session_resumed","deliverer":"human","timestamp":101}',
);

afterEach(({ task }) => {
  const directory = join(tmpdir(), 'ah-question-tests');
  mkdirSync(directory, { recursive: true });
  const path = join(directory, `${randomUUID()}.log`);
  writeFileSync(path, `${task.name}\n${document.body.innerHTML}`);
  if (task.result?.state === 'fail') console.error(`Question regression log: ${path}`);
  cleanup();
});

describe('agent question resolution', () => {
  for (const kind of ['single_choice', 'multi_choice', 'free_form', 'confirmation'] as const) {
    it(`hides all ${kind} controls without a handler`, () => {
      render(() => (
        <AgentQuestionCard
          request="q"
          prompt="Choose"
          kind={kind}
          timestamp="now"
          options={[{ label: 'Alpha' }]}
        />
      ));
      const card = screen.getByTestId('agent-question-card');
      expect(card.querySelector('button, textarea, input')).toBeNull();
    });
  }

  it('shared adapter retires a question on a live resume', async () => {
    let receive!: (event: SessionEvent) => void;
    render(() => (
      <SharedActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    await screen.findByTestId('agent-question-submit');
    receive(resumed);
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
  });

  it('same-timestamp resume does not retire the next question or reopen replayed history', async () => {
    const events = [question(), { ...resumed, timestamp: 100 }, question('q2', 100)];
    const [history, setHistory] = createSignal(events);
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={history()}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={() => () => {}}
      />
    ));
    await waitFor(() => expect(screen.getAllByTestId('agent-question-submit')).toHaveLength(1));
    setHistory([...events, question()]);
    expect(screen.getAllByTestId('agent-question-submit')).toHaveLength(1);
  });

  it('read-only history has no answer composer but preserves the options', async () => {
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        subscribeToSessionEvents={() => () => {}}
      />
    ));
    await screen.findByTestId('agent-question-card');
    expect(screen.queryByTestId('agent-question-submit')).toBeNull();
    expect(screen.queryByRole('radio')).toBeNull();
    expect(screen.getByText('Alpha')).toBeTruthy();
  });

  it('retires a hydrated question followed by a resume', async () => {
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question(), resumed]}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={() => () => {}}
      />
    ));
    await screen.findByTestId('agent-question-card');
    expect(screen.queryByTestId('agent-question-submit')).toBeNull();
    expect(screen.queryByTestId('agent-question-blocked-banner')).toBeNull();
  });

  for (const status of ['completed', 'failed', 'cancelled'] as SessionStatus[]) {
    it(`retires questions when authoritative status is ${status}`, async () => {
      render(() => (
        <ActivityTimeline
          sessionId="s"
          initialEventsOwnerSessionId="s"
          initialEvents={[question()]}
          sessionStatus={status}
          onAnswerQuestion={vi.fn()}
          subscribeToSessionEvents={() => () => {}}
        />
      ));
      await screen.findByTestId('agent-question-card');
      expect(screen.queryByTestId('agent-question-submit')).toBeNull();
      expect(screen.queryByTestId('agent-question-blocked-banner')).toBeNull();
    });
  }

  it('retires on live resume, keeps a later question pending, and handles terminal SSE', async () => {
    let receive!: (event: SessionEvent) => void;
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    await screen.findByTestId('agent-question-submit');
    receive(resumed);
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
    receive(question('q2', 102));
    await waitFor(() => expect(screen.getAllByTestId('agent-question-submit')).toHaveLength(1));
    receive({
      type: 'status',
      sessionId: 's',
      status: 'completed',
      ts: new Date(103_000).toISOString(),
    });
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
  });

  it('resolves late REST history against an earlier live resume and resets on navigation', async () => {
    const [sessionId, setSessionId] = createSignal('s');
    const [events, setEvents] = createSignal<SessionEvent[]>([]);
    let receive!: (event: SessionEvent) => void;
    render(() => (
      <ActivityTimeline
        sessionId={sessionId()}
        initialEventsOwnerSessionId={sessionId()}
        initialEvents={events()}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    receive(resumed);
    setEvents([question()]);
    await screen.findByTestId('agent-question-card');
    expect(screen.queryByTestId('agent-question-submit')).toBeNull();
    setSessionId('other');
    await screen.findByTestId('agent-question-submit');
  });
});

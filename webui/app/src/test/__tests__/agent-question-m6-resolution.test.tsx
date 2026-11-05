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
import { AgentQuestionLifecycle } from '@agent-harbor/webui-shared/components/task-details/cards/agent-question-lifecycle';
import { sessionEventTimestampOrderKey } from '~/hooks/useActivityTimeline';
import { AgentQuestionCard } from '@agent-harbor/webui-shared/components/task-details/cards/AgentQuestionCard';
import { ActivityTimeline as SharedActivityTimeline } from '@agent-harbor/webui-shared/components/task-details/ActivityTimeline';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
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

  it('keeps a delivered answer pending until a confirmed resume', async () => {
    let receive!: (event: SessionEvent) => void;
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={vi.fn().mockResolvedValue(undefined)}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    fireEvent.click(await screen.findByRole('radio', { name: 'Alpha' }));
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await screen.findByText('Answer sent; waiting for the agent to continue.');
    expect(screen.getByText('AGENT QUESTION — PENDING')).toBeTruthy();
    expect(screen.queryByText('Alpha — Chosen')).toBeNull();
    receive(resumed);
    await screen.findByText('Alpha — Chosen');
  });

  it('does not claim a submitted option was chosen on an unattributed resume', async () => {
    let receive!: (event: SessionEvent) => void;
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={vi.fn().mockResolvedValue(undefined)}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    fireEvent.click(await screen.findByRole('radio', { name: 'Alpha' }));
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    await screen.findByText('Answer sent; waiting for the agent to continue.');
    receive(JSON.parse('{"type":"session_resumed","deliverer":"unknown","timestamp":101}'));
    await screen.findByText('AGENT QUESTION — RESOLVED');
    expect(screen.queryByText('Alpha — Chosen')).toBeNull();
    expect(screen.queryByText('Beta — Chosen')).toBeNull();
  });

  it('retains the confirmed choice when resume arrives before the POST response', async () => {
    let receive!: (event: SessionEvent) => void;
    let delivered!: () => void;
    const delivery = new Promise<void>(resolve => {
      delivered = resolve;
    });
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={() => delivery}
        subscribeToSessionEvents={(_id, callback) => {
          receive = callback;
          return () => {};
        }}
      />
    ));
    fireEvent.click(await screen.findByRole('radio', { name: 'Alpha' }));
    fireEvent.click(screen.getByTestId('agent-question-submit'));
    receive(resumed);
    await screen.findByText('AGENT QUESTION — RESOLVED');
    delivered();
    await screen.findByText('Alpha — Chosen');
    expect(screen.queryByText('Beta — Chosen')).toBeNull();
  });

  it('retires dated questions on each undated live resume', async () => {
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
    receive(JSON.parse('{"type":"session_resumed","deliverer":"unknown"}'));
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
    receive(question('second', 200));
    await screen.findByTestId('agent-question-submit');
    receive(JSON.parse('{"type":"session_resumed","deliverer":"unknown"}'));
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
  });

  it('deduplicates REST and SSE lifecycle copies by semantic identity', () => {
    const lifecycle = new AgentQuestionLifecycle(sessionEventTimestampOrderKey);
    expect(lifecycle.observe(question())).toBe(true);
    const replay = JSON.parse(JSON.stringify({ extraTransportField: true, ...question() }));
    expect(lifecycle.observe(replay)).toBe(false);
  });

  it('does not let an undated event scramble dated lifecycle ordering', async () => {
    const undated = JSON.parse(JSON.stringify({ ...question('undated'), timestamp: undefined }));
    const earlierResume = JSON.parse(JSON.stringify({ ...resumed, timestamp: 150 }));
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question('later', 200), undated, earlierResume]}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={() => () => {}}
      />
    ));
    await screen.findByRole('radiogroup', { name: 'Choose later' });
    expect(screen.getAllByTestId('agent-question-submit')).toHaveLength(1);
  });

  it('retires an existing card when authoritative status changes', async () => {
    const [status, setStatus] = createSignal<SessionStatus>('running');
    render(() => (
      <ActivityTimeline
        sessionId="s"
        sessionStatus={status()}
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={() => () => {}}
      />
    ));
    await screen.findByRole('radiogroup', { name: 'Choose q1' });
    expect(screen.getByRole('article', { name: /AGENT QUESTION — PENDING/i })).toBeTruthy();
    setStatus('completed');
    await waitFor(() => expect(screen.queryByRole('radio')).toBeNull());
    expect(screen.getByRole('article', { name: /AGENT QUESTION — RESOLVED/i })).toBeTruthy();
  });

  it('labels resolved options and reports the confirmed choice', () => {
    render(() => (
      <AgentQuestionCard
        request="q"
        prompt="Choose storage"
        kind="single_choice"
        timestamp="now"
        answered
        answer={{ optionIds: ['pg'] }}
        options={[
          { id: 'pg', label: 'Postgres' },
          { id: 'sqlite', label: 'SQLite' },
        ]}
      />
    ));
    expect(screen.getByRole('list', { name: 'Choose storage' }).textContent).toContain(
      'Postgres — Chosen',
    );
    expect(screen.queryByText('SQLite — Chosen')).toBeNull();
    expect(screen.getByText('SQLite')).toBeTruthy();
    expect(screen.getByText('AGENT QUESTION — RESOLVED')).toBeTruthy();
    expect(screen.queryByText('⚠')).toBeNull();
  });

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
    screen.getAllByRole('radio')[0]!.focus();
    receive(resumed);
    await waitFor(() => expect(screen.queryByTestId('agent-question-submit')).toBeNull());
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId('agent-question-card')),
    );
    await waitFor(() =>
      expect(screen.getByTestId('activity-timeline-announcer').textContent).toContain('resolved'),
    );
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
    expect(screen.getByTestId('agent-question-blocked-banner').textContent).toContain(
      'Agent is waiting for an answer',
    );
    expect(screen.getByRole('list', { name: 'Choose q1' })).toBeTruthy();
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

  // Inbox-on-stop (specs/Agent-Question-Automation.md § "Human Fallback"): a
  // session that stops on a question is answered from its page, so neither
  // the authoritative status nor a live `stopped` status retires it. (The
  // retired Input Required Modal was the only place this held before.)
  it('keeps a stopped session question answerable, from its status and a live stop', async () => {
    let push: ((event: SessionEvent) => void) | undefined;
    render(() => (
      <ActivityTimeline
        sessionId="s"
        initialEventsOwnerSessionId="s"
        initialEvents={[question()]}
        sessionStatus={'stopped' as SessionStatus}
        onAnswerQuestion={vi.fn()}
        subscribeToSessionEvents={(_id, onEvent) => {
          push = onEvent as (event: SessionEvent) => void;
          return () => {};
        }}
      />
    ));
    await screen.findByRole('radiogroup', { name: 'Choose q1' });
    push?.({ type: 'status', status: 'stopped', ts: '2026-11-05T00:00:00Z' } as SessionEvent);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(screen.getByRole('article', { name: /AGENT QUESTION — PENDING/i })).toBeTruthy();
    expect(screen.queryAllByRole('radio').length).toBeGreaterThan(0);
  });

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
    receive(JSON.parse(JSON.stringify({ ...resumed, timestamp: 1_791_804_100_250 })));
    setEvents([question('q1', 1_791_804_100_100)]);
    await screen.findByTestId('agent-question-card');
    expect(screen.queryByTestId('agent-question-submit')).toBeNull();
    setSessionId('other');
    await screen.findByTestId('agent-question-submit');
  });
});

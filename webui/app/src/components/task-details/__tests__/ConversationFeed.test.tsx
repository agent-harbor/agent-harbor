/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A conversation is drawn by the agent activity feed (ConversationFeed): the
 * task page's chat history view and the home page's Manager conversation.
 */

import { createSignal } from 'solid-js';
import { cleanup, render, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ConversationFeed } from '../ConversationFeed';
import type { ConversationTurnLike } from '../../../lib/conversation-events';
import { chatHistoryTurns } from '../../../pages/task-details/chat-history-turns';

afterEach(() => cleanup());

const rows = (root: ParentNode) => [...root.querySelectorAll('[data-feed-row]')];

describe('ConversationFeed', () => {
  it("draws a provider chat's turns as the feed's rows, with their citations and friendly model names", async () => {
    const turns = chatHistoryTurns([
      {
        turnIndex: 0,
        role: 'user',
        content: 'What does level-triggered mean?',
        timestamp: '2026-11-18T08:19:00Z',
      },
      {
        turnIndex: 1,
        role: 'assistant',
        model: 'gpt-5',
        content: 'The ledger is recomputed from the records each time [1].',
        timestamp: '2026-11-18T08:20:00Z',
        citations: [
          {
            url: 'https://example.test/level-triggered',
            title: 'Level- vs edge-triggered',
            marker: 1,
          },
        ],
      },
    ]);
    const { container } = render(() => <ConversationFeed conversationId="chat-1" turns={turns} />);
    await waitFor(() => expect(rows(container)).toHaveLength(2));
    const [user, reply] = rows(container);
    expect(user!.getAttribute('data-author')).toBe('self');
    expect(reply!.getAttribute('data-author')).toBe('agent');
    // A conversation's last reply is a message, not a completion summary.
    expect(reply!.getAttribute('data-row-kind')).toBe('message');
    expect(reply!.querySelector('[data-testid="citation-chip"]')?.getAttribute('href')).toBe(
      'https://example.test/level-triggered',
    );
    expect(container.textContent).not.toContain('gpt-5');
  });

  it('shows a pending turn once the server lists the turn it became', async () => {
    const operator = (id: number, at: string): ConversationTurnLike => ({
      id,
      author: 'self',
      text: 'Approve it',
      at,
    });
    const [turns, setTurns] = createSignal<ConversationTurnLike[]>([
      { id: 1, author: 'agent', text: 'Two AREQs wait for approval.', at: '2026-11-18T08:00:00Z' },
      operator(-1, '2026-11-18T08:01:00Z'),
    ]);
    const { container } = render(() => <ConversationFeed conversationId="c" turns={turns()} />);
    await waitFor(() => expect(rows(container)).toHaveLength(2));
    setTurns([turns()[0]!, operator(2, '2026-11-18T08:01:01Z')]);
    await waitFor(() =>
      expect(rows(container).filter(row => row.textContent?.includes('Approve it'))).toHaveLength(
        1,
      ),
    );
    expect(rows(container)).toHaveLength(2);
  });
});

describe('ConversationFeed links', () => {
  it('shows the fork that served a turn as a chip under the message, linking to it, and drops a link off the app', async () => {
    const turns: ConversationTurnLike[] = [
      {
        id: 1,
        author: 'agent',
        text: 'Planned.',
        at: '2026-11-18T08:00:00Z',
        links: [
          { href: '/tasks/fork-7', label: 'fork-7', title: 'The fork that served this turn' },
          { href: '//evil.example/x', label: 'evil' },
        ],
      },
    ];
    const { container } = render(() => <ConversationFeed conversationId="c" turns={turns} />);
    await waitFor(() => expect(rows(container)).toHaveLength(1));
    const chips = [...container.querySelectorAll('[data-testid="app-link-chip"]')];
    expect(chips.map(chip => chip.getAttribute('href'))).toEqual(['/tasks/fork-7']);
    expect(chips[0]!.textContent).toBe('fork-7');
    expect(chips[0]!.getAttribute('target')).toBeNull();
  });
});

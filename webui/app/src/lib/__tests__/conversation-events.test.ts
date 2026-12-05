/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A conversation's turns are the activity feed's rows (lib/conversation-events.ts).
 */

import { describe, expect, it } from 'vitest';
import { toFeedItems } from '@agent-harbor/webui-shared/lib/activity-feed/feed-items';

import { conversationEvents } from '../conversation-events';

const TURNS = [
  { id: 1, author: 'self' as const, text: 'Plan the home page demo', at: '2026-11-20T10:00:00Z' },
  {
    id: 2,
    author: 'agent' as const,
    text: 'Here is a plan:\n\n- one\n- two',
    at: '2026-11-20T10:00:10Z',
    model: 'claude-sonnet-4-5',
    citations: [{ url: 'https://example.com/spec', title: 'Spec' }],
  },
  {
    id: 3,
    author: 'system' as const,
    text: 'The Manager could not answer turn 1.',
    at: '2026-11-20T10:01:00Z',
  },
  { id: 4, author: 'agent' as const, text: 'Done.', at: '2026-11-20T10:02:00Z' },
];

describe('conversationEvents', () => {
  it('draws each turn as the feed row of its author', () => {
    const items = toFeedItems(conversationEvents(TURNS), 1, { completion: false });
    expect(items.map(item => [item.kind, item.author.role])).toEqual([
      ['user', 'self'],
      ['message', 'agent'],
      ['other', 'system'],
      ['message', 'agent'],
    ]);
    expect(items[0]!.text).toBe('Plan the home page demo');
    expect(items[1]!.model?.friendly).toBe('Sonnet 4.5');
    expect(items[1]!.citations).toEqual(TURNS[1]!.citations);
    expect(items[2]!.title).toBe('The Manager could not answer turn 1.');
    expect(items[0]!.startMs).toBe(Date.parse('2026-11-20T10:00:00Z'));
  });

  it('keeps the completion summary for sessions, not for conversations', () => {
    const events = conversationEvents(TURNS);
    expect(toFeedItems(events, 1).at(-1)!.kind).toBe('completed');
    expect(toFeedItems(events, 1, { completion: false }).at(-1)!.kind).toBe('message');
  });

  it('keeps two turns with the same words apart', () => {
    const same = [
      { id: 1, author: 'self' as const, text: 'ok', at: 1000 },
      { id: 2, author: 'self' as const, text: 'ok', at: 1000 },
    ];
    const events = conversationEvents(same);
    expect(JSON.stringify(events[0])).not.toBe(JSON.stringify(events[1]));
  });
});

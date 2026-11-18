/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The turn card keeps the markup of the task page's Conversation History
 * Viewer it was lifted from: its test ids, the role attribute and the
 * operator's colours, so the task page renders as before.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { ConversationTurnCard } from '../ConversationTurnCard';

afterEach(() => cleanup());

describe('ConversationTurnCard', () => {
  it('renders a user turn as the task page did', () => {
    render(() => (
      <ConversationTurnCard
        speaker="user"
        role="user"
        mine
        content="Hello **there**"
        model="gpt-5"
        timestamp="08:00"
        citations={[{ url: 'https://example.test/a', title: 'A' }]}
      />
    ));
    const card = screen.getByTestId('chat-conversation-turn');
    expect(card.getAttribute('data-turn-role')).toBe('user');
    expect(card.className).toContain('border-brand/25');
    expect(card.className).toContain('bg-brand/5');
    expect(card.textContent).toContain('user');
    expect(card.textContent).toContain('gpt-5');
    expect(card.textContent).toContain('08:00');
    expect(screen.getByTestId('chat-conversation-turn-content').textContent).toContain('Hello');
    expect(screen.getAllByTestId('citation-chip')).toHaveLength(1);
  });

  it("renders another speaker's turn in the card colours, with no chips when there are no citations", () => {
    render(() => (
      <ConversationTurnCard speaker="assistant" role="assistant" mine={false} content="Hi" />
    ));
    const card = screen.getByTestId('chat-conversation-turn');
    expect(card.className).toContain('bg-surface-card');
    expect(screen.queryByTestId('citation-chips')).toBeNull();
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A conversation's turns as agent activity events, so the official agent
 * activity feed (`ActivityFeed`, specs/Design-System/WebUI/activity-feed.md)
 * draws a conversation exactly as it draws a session: the operator's turns
 * are its user bubbles, the other side's turns its agent prose, a system turn
 * its centred divider. The home page's Manager conversation and the task
 * page's chat history view (a provider's `ChatHistorySessionDetailDto`) both
 * go through it; there is no second conversation renderer.
 */

import type { SessionEvent } from '@agent-harbor/rest-client';

/** Who spoke, in the feed's terms (FEED author roles). */
export type ConversationTurnAuthor = 'self' | 'agent' | 'system';

export interface ConversationTurnLike {
  /** The turn's identity in its conversation (a seq, an index). */
  id: string | number;
  author: ConversationTurnAuthor;
  /** Markdown. */
  text: string;
  /** When the turn was written: an ISO 8601 string or Unix milliseconds. */
  at?: string | number | null | undefined;
  /** The model that wrote an agent turn (its mark, FEED-11). */
  model?: string | null | undefined;
  /** The turn's raw citations; the feed's `CitationChips` validates them. */
  citations?: unknown;
  /** Links into the app shown with the citations (the fork that served a Manager turn). */
  links?: readonly { href: string; label: string; title?: string }[] | undefined;
}

function millis(at: ConversationTurnLike['at']): number {
  if (typeof at === 'number' && Number.isFinite(at)) return at;
  const parsed = typeof at === 'string' ? Date.parse(at) : NaN;
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * The events of a conversation, one per turn, in order. They name no
 * session: the feed is given them as its batch (`initialEventsOwnerSessionId`).
 */
export function conversationEvents(turns: readonly ConversationTurnLike[]): SessionEvent[] {
  return turns.map(turn => {
    const timestamp = millis(turn.at);
    const extra = {
      turn_id: String(turn.id),
      ...(turn.citations !== undefined && turn.citations !== null
        ? { citations: turn.citations }
        : {}),
      ...(turn.links?.length ? { links: turn.links } : {}),
    };
    if (turn.author === 'self') {
      return {
        type: 'user_input',
        content: turn.text,
        input_type: 'text',
        timestamp,
        ...extra,
      } as unknown as SessionEvent;
    }
    if (turn.author === 'system') {
      // A note the server wrote into the conversation: the feed's centred
      // system divider (`conversation_note`, feed-items.ts).
      return {
        type: 'conversation_note',
        message: turn.text,
        timestamp,
        ...extra,
      } as unknown as SessionEvent;
    }
    return {
      type: 'thought',
      thought: turn.text,
      timestamp,
      ...(turn.model ? { model: turn.model } : {}),
      ...extra,
    } as unknown as SessionEvent;
  });
}

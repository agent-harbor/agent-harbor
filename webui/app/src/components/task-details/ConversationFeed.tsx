/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A conversation drawn by the agent activity feed (`ActivityFeed`,
 * specs/Design-System/WebUI/activity-feed.md): the home page's Manager
 * conversation and the task page's chat history view. The turns become the
 * feed's events (`lib/conversation-events.ts`); the feed draws them with its
 * rows, grouping, times, author marks, Markdown, citations, follow-the-bottom
 * and Jump to latest. Nothing here draws a turn.
 */

import { createMemo, type JSX } from 'solid-js';

import type { SessionEvent } from '@agent-harbor/rest-client';

import { conversationEvents, type ConversationTurnLike } from '../../lib/conversation-events';
import { ActivityFeed } from './ActivityFeed';

export interface ConversationFeedProps {
  /** The conversation's identity (a new one starts a new feed). */
  conversationId: string;
  /** The turns, oldest first. */
  turns: readonly ConversationTurnLike[];
  /** A row before the first turn (the event a conversation started on, HOME-22). */
  leading?: JSX.Element;
  class?: string;
}

const same = (a: SessionEvent, b: SessionEvent | undefined) =>
  b !== undefined && JSON.stringify(a) === JSON.stringify(b);

export function ConversationFeed(props: ConversationFeedProps): JSX.Element {
  const events = createMemo(() => conversationEvents(props.turns));
  // The feed adds the events it is given and never takes one back. A list
  // that is not the previous one extended (a pending turn replaced by the one
  // the server stored, or withdrawn when it could not be sent) starts the
  // feed again under a new key.
  let previous: SessionEvent[] = [];
  let previousId = '';
  let generation = 0;
  const key = createMemo(() => {
    const next = events();
    const id = props.conversationId;
    if (id !== previousId) generation = 0;
    else if (previous.length > next.length || !previous.every((e, i) => same(e, next[i])))
      generation++;
    previous = next;
    previousId = id;
    return `conversation:${id}#${generation}`;
  });
  return (
    <ActivityFeed
      sessionId={key()}
      initialEvents={events}
      initialEventsOwnerSessionId={key}
      sessionStatus="completed"
      readOnly
      conversation
      {...(props.leading !== undefined ? { leading: props.leading } : {})}
      {...(props.class !== undefined ? { class: props.class } : {})}
    />
  );
}

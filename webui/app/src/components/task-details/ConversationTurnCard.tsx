/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One turn of a conversation, as the task page's chat history shows it: who
 * spoke, what model and when, the Markdown text and its citation chips. The
 * task page's Conversation History Viewer and the home page's Manager
 * conversation (TDP-AREQ17) both render their turns with it.
 */

import { type JSX } from 'solid-js';

import { ActivityCard } from '@agent-harbor/webui-shared/components/task-details/ActivityCard';

import { CitationChips } from '@agent-harbor/webui-shared/components/markdown/CitationChips';
import { Markdown } from '@agent-harbor/webui-shared/components/markdown/Markdown';
import { modelLabel, modelTooltip } from '@agent-harbor/webui-shared/lib/model-display-name';

export interface ConversationTurnCardProps {
  /** Who spoke, as shown (`user`, `assistant`, `You`, `Manager`). */
  speaker: string;
  /** The operator's own turn: the feed's user row (its avatar in the user colour). */
  mine: boolean;
  /** Markdown. */
  content: string;
  model?: string | null | undefined;
  /** As shown; the caller formats it. */
  timestamp?: string | null | undefined;
  /** The turn's raw citations; `CitationChips` validates them and shows none when empty. */
  citations?: unknown;
  /** More of the header, e.g. a link to the fork that served the turn. */
  meta?: JSX.Element;
  /** `data-turn-role`. */
  role: string;
  /** The turn's place in the conversation: every other row gets the feed's faint tint. */
  index?: number;
}

/**
 * A turn drawn as a row of the task page's activity feed (the shared
 * `ActivityCard`: avatar, speaker, model, time; no border, no card of its own),
 * so a conversation reads like the feed (WHOME-AREQ7, the operator 2026-11-19).
 */
export function ConversationTurnCard(props: ConversationTurnCardProps): JSX.Element {
  return (
    <div data-testid="chat-conversation-turn" data-turn-role={props.role}>
      <ActivityCard
        type={props.mine ? 'user' : 'thought'}
        title={props.speaker}
        senderName={props.speaker}
        actionLabel={modelLabel(props.model) || undefined}
        actionTitle={modelTooltip(props.model)}
        timestamp={props.timestamp ?? ''}
        index={props.index}
        meta={props.meta}
        collapsedBodyClass=""
      >
        <Markdown source={props.content} testId="chat-conversation-turn-content" />
        <CitationChips citations={props.citations} />
      </ActivityCard>
    </div>
  );
}

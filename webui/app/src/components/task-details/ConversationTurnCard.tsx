/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One turn of a conversation, as the task page's chat history shows it: who
 * spoke, what model and when, the Markdown text and its citation chips. The
 * task page's Conversation History Viewer and the home page's Manager
 * conversation (TDP-AREQ17) both render their turns with it.
 */

import { Show, type JSX } from 'solid-js';

import { CitationChips } from '../markdown/CitationChips';
import { Markdown } from '../markdown/Markdown';

export interface ConversationTurnCardProps {
  /** Who spoke, as shown (`user`, `assistant`, `You`, `Manager`). */
  speaker: string;
  /** The operator's own turn, drawn in the brand colour. */
  mine: boolean;
  /** Markdown. */
  content: string;
  model?: string | null | undefined;
  /** As shown; the caller formats it. */
  timestamp?: string | null | undefined;
  /** The turn's raw citations; `CitationChips` validates them and shows none when empty. */
  citations?: unknown;
  /** More of the header's right side, e.g. a link to the fork that served the turn. */
  meta?: JSX.Element;
  /** `data-turn-role`. */
  role: string;
}

export function ConversationTurnCard(props: ConversationTurnCardProps): JSX.Element {
  return (
    <div
      class={`rounded-lg border p-3 ${
        props.mine ? 'border-brand/25 bg-brand/5' : 'border-bdr-subtle bg-surface-card'
      }`}
      data-testid="chat-conversation-turn"
      data-turn-role={props.role}
    >
      <div class="mb-1.5 flex items-center justify-between gap-2 text-[11px] text-muted">
        <span class="font-semibold uppercase tracking-wider text-secondary">{props.speaker}</span>
        <div class="flex items-center gap-2">
          {props.meta}
          <Show when={props.model}>
            <span class="font-mono">{props.model}</span>
          </Show>
          <Show when={props.timestamp}>
            <span>{props.timestamp}</span>
          </Show>
        </div>
      </div>
      <Markdown source={props.content} testId="chat-conversation-turn-content" />
      <CitationChips citations={props.citations} />
    </div>
  );
}

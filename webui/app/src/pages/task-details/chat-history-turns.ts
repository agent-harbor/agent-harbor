/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A provider chat's turns (`ChatHistorySessionDetailDto`) as the turns the
 * activity feed draws (`ConversationFeed`): the operator's own messages are
 * `self`, a `system` message the system's, every other role (assistant,
 * model, tool) the agent's.
 */

import type { ConversationTurnLike } from '../../lib/conversation-events';
import type { ChatHistoryTurnDto } from './history-types';

export function chatHistoryTurns(turns: readonly ChatHistoryTurnDto[]): ConversationTurnLike[] {
  return turns.map(turn => {
    const role = turn.role.toLowerCase();
    return {
      id: turn.turnIndex,
      author: role === 'user' ? 'self' : role === 'system' ? 'system' : 'agent',
      text: turn.content,
      at: turn.timestamp,
      model: turn.model,
      citations: turn.citations,
    };
  });
}

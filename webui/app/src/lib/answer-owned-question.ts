/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import type { AgentQuestionAnswer } from '@agent-harbor/webui-shared/api';

/** Bind a card's answer endpoint to the session which rendered it. */
export function answerOwnedQuestion(
  ownerSessionId: string,
  focusedSessionId: () => string | undefined | null,
  isTerminal: () => boolean,
  deliver: (session: string, request: string, answer: AgentQuestionAnswer) => Promise<void>,
) {
  return async (request: string, answer: AgentQuestionAnswer): Promise<void> => {
    const sessionId = focusedSessionId();
    if (!sessionId || sessionId !== ownerSessionId || isTerminal()) {
      throw new Error('This question’s session is no longer available for answers.');
    }
    await deliver(ownerSessionId, request, answer);
  };
}

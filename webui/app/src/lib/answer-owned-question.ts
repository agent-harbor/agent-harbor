/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import type { AgentQuestionAnswer } from '@agent-harbor/webui-shared/api';

/**
 * Whether a session in `status` no longer takes answers to its questions.
 *
 * A final status closes them. A dormant one does not: a session that was
 * stopped, or whose execution was lost (`interrupted`, NI-OD5), on a question
 * is answered from its page, and answering resumes it
 * (specs/Agent-Question-Automation.md § "Human Fallback: Inline Card +
 * Inbox-on-Stop"; specs/Session-Activity-States.md § A stop or a lost execution
 * does not end a session).
 */
export function sessionClosedToAnswers(isTerminal: boolean, status: string | undefined): boolean {
  return isTerminal && status !== 'stopped' && status !== 'interrupted';
}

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

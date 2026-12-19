/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */
import type { AgentQuestionAnswer } from '@agent-harbor/webui-shared/api';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/**
 * Whether a session in `status` no longer takes answers to its questions.
 *
 * Only a status that ends the session for good closes them: `cancelled`, or
 * `reclaimed` (its resources are released, so no answer can be delivered).
 * Every other final status only says the agent process ended. A session that
 * was stopped, whose execution was lost (`interrupted`), or whose process
 * ended with `completed`, `failed` or `finished`, still has its question
 * open, and answering it from the page resumes the session
 * (specs/Session-Activity-States.md § A question outlives its agent, NI-OD5;
 * specs/Agent-Question-Automation.md § "Human Fallback: Inline Card +
 * Inbox-on-Stop"). A terminal session whose status is not known yet is
 * treated as closed, since nothing says it can still be resumed.
 */
export function sessionClosedToAnswers(isTerminal: boolean, status: string | undefined): boolean {
  if (!isTerminal) return false;
  return status === undefined || status === 'cancelled' || status === 'reclaimed';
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
      throw new Error(format(t`This question’s session is no longer available for answers.`));
    }
    await deliver(ownerSessionId, request, answer);
  };
}

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox card's reply (`POST /sessions/{id}/prompt`): sent only when the
 * session accepted it. A prompt the session did not accept (a refusal, or a
 * delivery not confirmed yet: the machine running the session is still
 * delivering it, G1 f4) fails the reply with the reason, so the card keeps
 * the text and shows why, as the task page keeps its composer.
 */

/** What a prompt answer says, as far as the reply needs it. */
export interface PromptAnswer {
  accepted: boolean;
  stopReason?: string | null;
  stopDetail?: string | null;
  operationId?: string | null;
  originQueued?: boolean | null;
}

/** Why a prompt that was not accepted was not, for the card to show. */
export function promptNotConfirmed(answer: PromptAnswer): string {
  if (answer.originQueued || answer.stopReason === 'delivery_uncertain') {
    return (
      'Not confirmed yet: the session is still receiving it' +
      (answer.stopDetail ? ` (${answer.stopDetail})` : '') +
      '. Check the session before sending it again.'
    );
  }
  const reason = answer.stopReason ?? 'rejected';
  return (
    `The reply was not delivered: ${reason}` + (answer.stopDetail ? ` (${answer.stopDetail})` : '')
  );
}

/** Send `text` as the session's next turn; rejects unless it was accepted. */
export async function sendReply(
  promptSession: (sessionId: string, text: string) => Promise<PromptAnswer>,
  sessionId: string,
  text: string,
): Promise<void> {
  const answer = await promptSession(sessionId, text);
  if (!answer.accepted) {
    throw new Error(promptNotConfirmed(answer));
  }
}

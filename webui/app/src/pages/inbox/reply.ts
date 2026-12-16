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

import { format, t } from '@agent-harbor/webui-shared/l10n';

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
  // The stop reason (a server code) and its detail are the server's words, shown as they are.
  const detail = answer.stopDetail;
  if (answer.originQueued || answer.stopReason === 'delivery_uncertain') {
    return detail
      ? format(
          t({
            comment: 'detail is what the server said about the delivery',
          })`Not confirmed yet: the session is still receiving it (${detail}). Check the session before sending it again.`,
        )
      : format(
          t`Not confirmed yet: the session is still receiving it. Check the session before sending it again.`,
        );
  }
  const reason = answer.stopReason;
  if (!reason) {
    return detail
      ? format(
          t({
            comment: 'detail is what the server said about the refusal',
          })`The reply was not delivered: rejected (${detail})`,
        )
      : format(t`The reply was not delivered: rejected`);
  }
  return detail
    ? format(
        t({
          comment:
            "reason is the server's stop reason code; detail is what the server said about it",
        })`The reply was not delivered: ${reason} (${detail})`,
      )
    : format(
        t({
          comment: "reason is the server's stop reason code",
        })`The reply was not delivered: ${reason}`,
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

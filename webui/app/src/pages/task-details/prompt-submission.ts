/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's send state, as the Instructions Card reads it
 * (`submissionState`, instruction-card.md CARD-32): `submitting` while the
 * send is under way, `confirmed` for a moment once the server accepts it,
 * then `idle`; `idle` at once when it refuses it or the send fails.
 *
 * The card clears its text when its send turns `confirmed` and keeps it when
 * the send returns to `idle` without that. So the return to idle after one
 * confirmation must not fall on the next send: a send begun while the last
 * one's confirmation shows cancels that return. Sending queued instructions
 * one after another (CARD-33) is the ordinary case.
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

import type { SubmissionState } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';

/** How long `confirmed` shows before the state returns to idle. */
export const CONFIRMED_SHOWN_MS = 1200;

export interface PromptSubmission {
  /** The card's `submissionState`. */
  state: Accessor<SubmissionState>;
  /** A send starts: `submitting`, and any pending return to idle is cancelled. */
  begin: () => void;
  /** The send ended: accepted, `confirmed` for a moment; otherwise `idle`. */
  settle: (accepted: boolean) => void;
}

/** The send state; call inside a reactive owner (its timer ends with it). */
export function createPromptSubmission(): PromptSubmission {
  const [state, setState] = createSignal<SubmissionState>('idle');
  let returnToIdle: ReturnType<typeof setTimeout> | undefined;
  const cancelReturn = () => {
    if (returnToIdle === undefined) return;
    clearTimeout(returnToIdle);
    returnToIdle = undefined;
  };
  onCleanup(cancelReturn);

  return {
    state,
    begin: () => {
      cancelReturn();
      setState('submitting');
    },
    settle: accepted => {
      cancelReturn();
      if (!accepted) {
        setState('idle');
        return;
      }
      setState('confirmed');
      returnToIdle = setTimeout(() => {
        returnToIdle = undefined;
        setState('idle');
      }, CONFIRMED_SHOWN_MS);
    },
  };
}

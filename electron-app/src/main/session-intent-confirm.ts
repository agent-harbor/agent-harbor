// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The confirmation an OS link's session intent asks first (`specs/Intents.md`
 * § Deciding, "Asking"): the confirm answer is ignored for the first 500 ms the
 * dialog is shown, an unanswered confirmation is cancelled after 60 s, and while
 * one is open a further intent from `os` is refused, so a page cannot stack
 * dialogs.
 *
 * These are the rules of the Rust gate, `OsConfirmationGate` in
 * `crates/ah-intents/src/confirm.rs`, which the Electron process cannot call
 * directly: the constants and the classification below mirror it, and the
 * tests in `__tests__/session-intent.test.ts` check them.
 *
 * The native dialog cannot disable its confirm button. A confirm answer that
 * comes within the arming delay is therefore refused, and it runs nothing, so
 * a click meant for something else cannot run the intent.
 */

/** How long the confirm answer is refused after the dialog is shown. */
export const ARMING_DELAY_MS = 500;

/** How long an unanswered confirmation stays open before it is cancelled. */
export const ANSWER_TIMEOUT_MS = 60_000;

/** What the dialog reported: Confirm, or Cancel (the default) or a close. */
export type DialogAnswer = 'confirm' | 'cancel';

/** What became of one confirmation. Only `confirmed` runs the intent. */
export type ConfirmOutcome = 'confirmed' | 'cancelled' | 'refused-early' | 'timed-out' | 'busy';

/**
 * Classifies the answer given at `answeredAt` to a dialog shown at `shownAt`,
 * all in the same clock's milliseconds.
 */
export function classifyAnswer(
  answer: DialogAnswer,
  shownAt: number,
  answeredAt: number,
): ConfirmOutcome {
  const elapsed = answeredAt - shownAt;
  if (answer === 'cancel') return elapsed >= ANSWER_TIMEOUT_MS ? 'timed-out' : 'cancelled';
  if (elapsed >= ANSWER_TIMEOUT_MS) return 'timed-out';
  if (elapsed < ARMING_DELAY_MS) return 'refused-early';
  return 'confirmed';
}

/** At most one confirmation from `os` is open at a time. */
export class OsConfirmationGate {
  private shownAt: number | null = null;

  /**
   * Opens a confirmation shown at `now`. Returns `false` (refuse, log) when one
   * is open; a confirmation past its timeout no longer counts as open.
   */
  open(now: number): boolean {
    if (this.isOpen(now)) return false;
    this.shownAt = now;
    return true;
  }

  /** Whether a confirmation is open at `now`. */
  isOpen(now: number): boolean {
    return this.shownAt !== null && now - this.shownAt < ANSWER_TIMEOUT_MS;
  }

  /** Marks the open confirmation as closed. */
  close(): void {
    this.shownAt = null;
  }
}

/**
 * Asks for one confirmation through `show`, which resolves with the dialog's
 * answer and is given an abort signal that fires at the timeout (the dialog
 * closes itself on the signal where the platform supports it; the answer is
 * classified by the clock either way).
 */
export async function askOsConfirmation(
  gate: OsConfirmationGate,
  now: () => number,
  show: (signal: AbortSignal) => Promise<DialogAnswer>,
): Promise<ConfirmOutcome> {
  const shownAt = now();
  if (!gate.open(shownAt)) return 'busy';
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), ANSWER_TIMEOUT_MS);
  try {
    const answer = await show(controller.signal);
    // The timer's abort is the timeout itself; the clock is read only for an
    // answer the user gave.
    if (controller.signal.aborted) return 'timed-out';
    return classifyAnswer(answer, shownAt, now());
  } finally {
    clearTimeout(timer);
    gate.close();
  }
}

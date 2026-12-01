/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A Manager's reframed question on the task page (specs/WebUI-Task-Details-Page.md
 * TDP-AREQ26; specs/Manager-Agent.md FM-AREQ55): the rules the form's embedded
 * session view, the top bar's Manager-and-asker pair and the disposition chips
 * follow, as plain functions so the components and their tests share them.
 */

import type {
  FeedbackResponseItem,
  InboxItem,
  InboxManagerDisposition,
  ManagerDispositionKind,
} from '@agent-harbor/rest-client';

/** The embedded session view's least height (TDP-AREQ26). */
const EMBEDDED_VIEW_MIN_HEIGHT_PX = 320;
/** The share of the form's height the embedded view takes when that is more. */
const EMBEDDED_VIEW_FORM_SHARE = 0.4;
/** Below this window width the embedded view starts collapsed to its "Show <session>" row. */
const EMBEDDED_VIEW_COLLAPSED_BELOW_PX = 600;

/** The embedded view's fixed height: the larger of 320 px and 40% of the form's height. */
export function embeddedViewHeight(formHeightPx: number): number {
  const share = Number.isFinite(formHeightPx) ? formHeightPx * EMBEDDED_VIEW_FORM_SHARE : 0;
  return Math.max(EMBEDDED_VIEW_MIN_HEIGHT_PX, Math.round(share));
}

/**
 * Whether the embedded view starts collapsed: below 600 px of window width, so
 * the question stays in view on a phone (WebUI-Task-Details-Page.md TDP-AREQ26;
 * the same 600 px phone breakpoint as Agent-Feedback.md → Related options).
 */
export function embeddedViewStartsCollapsed(viewportWidthPx: number): boolean {
  return viewportWidthPx < EMBEDDED_VIEW_COLLAPSED_BELOW_PX;
}

/** How large the embedded view is drawn: its fixed height, the form's full height, full screen. */
export type EmbeddedViewSize = 'fixed' | 'form' | 'fullscreen';

/** The session viewer's three views (TDP-AREQ11): the GUI feed, the terminal, the LLM traffic. */
export type SessionViewKind = 'activity' | 'terminal' | 'raw-llm';

/** What a disposition chip says: what the Manager did, or that the operator answered in the terminal. */
export type ManagerChipKind = ManagerDispositionKind | 'answered_in_terminal';

export const MANAGER_CHIP_LABEL: Record<ManagerChipKind, string> = {
  answered: 'Answered by the Manager',
  reframed: 'Reframed by the Manager',
  passed_on: 'Passed on by the Manager',
  proposed: 'Proposal by the Manager',
  answered_in_terminal: "Answered in the agent's terminal",
};

/**
 * The Manager's state on one open question, as the strip draws it: what it did
 * (`disposition`), whether a fork is composing a reframed question for it now,
 * and, for a passed-on or proposed item, its note and its draft answer.
 */
export interface ManagerQuestionState {
  disposition?: InboxManagerDisposition;
  /** A Manager's fork is composing a reframed question for this item. */
  composing?: boolean;
  /** The operator answered the owned original in the agent's own session. */
  answeredInTerminal?: boolean;
  /** The draft answer the Manager proposes (shown with **Send draft**). */
  proposal?: unknown;
  /** An open reframed question stands for this one (the Manager owns it). */
  reframedBy?: boolean;
}

/** The chip a question carries, if any. */
export function managerChipKind(state: ManagerQuestionState | undefined): ManagerChipKind | null {
  if (!state) return null;
  if (state.answeredInTerminal) return 'answered_in_terminal';
  return state.disposition?.kind ?? (state.reframedBy ? 'reframed' : null);
}

/**
 * The inbox item an open question stands for: the item whose parked request
 * is the question, else the item of that id (an async request's item is the
 * request itself).
 */
export function inboxItemForQuestion(
  questionId: string,
  items: readonly InboxItem[],
): InboxItem | undefined {
  return (
    items.find(item => item.requestId === questionId) ?? items.find(item => item.id === questionId)
  );
}

/**
 * The original question a reframed one stands for, among the open questions:
 * its request, else (an item without one) the asking session's open question.
 * Undefined when the original is not an open request here (a blocked question
 * that is no request, or one already answered).
 */
export function originalQuestionOf(
  reframed: Pick<FeedbackResponseItem, 'id' | 'reframes'>,
  questions: readonly FeedbackResponseItem[],
): FeedbackResponseItem | undefined {
  const reframes = reframed.reframes;
  if (!reframes) return undefined;
  if (reframes.requestId) return questions.find(question => question.id === reframes.requestId);
  return questions.find(
    question =>
      question.id !== reframed.id &&
      !question.reframes &&
      (question.id === reframes.inboxItemId || question.sessionId === reframes.sessionId),
  );
}

/** Which transcript of the Manager-and-asker pair the centre column shows. */
export type PairedTranscript = 'manager' | 'asker';

/**
 * The centre column's transcript while a reframed question is shown: the
 * operator's own choice in the pair when they made one, else the Manager's
 * while the form shows the embedded session view (which then shows the
 * asker), else the asking agent's.
 */
export function shownTranscript(input: {
  embeddedViewOpen: boolean;
  choice: PairedTranscript | null;
}): PairedTranscript {
  return input.choice ?? (input.embeddedViewOpen ? 'manager' : 'asker');
}

/**
 * Where the asking session's one terminal is drawn: in the form's embedded
 * view while it shows the TUI of the session the centre column also holds,
 * else in the centre column. One xterm per session on the page (TDP-AREQ26).
 */
export function terminalPlace(input: {
  embeddedViewOpen: boolean;
  embeddedView: SessionViewKind;
}): 'form' | 'column' {
  return input.embeddedViewOpen && input.embeddedView === 'terminal' ? 'form' : 'column';
}

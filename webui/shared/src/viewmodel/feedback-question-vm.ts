/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * How the WebUI names an open feedback request to the user
 * (specs/WebUI-Task-Details-Page.md TDP-AREQ22, amended 2026-11-19, later):
 * from the user's side it is a question from the agent, so the rows and the
 * opened form read "Question" ("Notice" for an `information` request), then
 * who asks, then the request's title. "Feedback request" stays the name in
 * the specs, the API and the code.
 */

import type { FeedbackResponseItem, FeedbackType, InboxItem } from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

/**
 * The kind a request is shown under: "Notice" for `information`, else
 * "Question". This is the machine value callers compare; show
 * `feedbackRequestKindText` instead.
 */
export function feedbackRequestKindLabel(type: FeedbackType | string): 'Question' | 'Notice' {
  return type === 'information' ? 'Notice' : 'Question';
}

/** The word a request is shown under, in the current locale. */
export function feedbackRequestKindText(type: FeedbackType | string): string {
  return feedbackRequestKindLabel(type) === 'Notice'
    ? format(t({ ctx: 'feedback request kind' })`Notice`)
    : format(t({ ctx: 'feedback request kind' })`Question`);
}

/**
 * How many question rows the strip shows at once (the amendment's default; the
 * operator may revise): with more, the strip pages by whole pages of this many.
 */
export const QUESTIONS_PER_PAGE = 3;

/** The number of pages `total` questions take (at least one). */
export function questionPageCount(total: number, perPage = QUESTIONS_PER_PAGE): number {
  return Math.max(1, Math.ceil(total / perPage));
}

/** The page (0-based) the question at `index` (0-based) is on. */
export function questionPageOf(index: number, perPage = QUESTIONS_PER_PAGE): number {
  return Math.max(0, Math.floor(index / perPage));
}

/** The questions a page shows: `start` (inclusive) to `end` (exclusive), 0-based. */
export function questionPageSlice(
  page: number,
  total: number,
  perPage = QUESTIONS_PER_PAGE,
): { start: number; end: number } {
  const last = questionPageCount(total, perPage) - 1;
  const clamped = Math.min(Math.max(0, page), last);
  const start = clamped * perPage;
  return { start, end: Math.min(total, start + perPage) };
}

/** The strip's header: `Questions 1–3 of 12` (1-based, inclusive, an en dash). */
export function questionStripHeader(
  page: number,
  total: number,
  perPage = QUESTIONS_PER_PAGE,
): string {
  const { start, end } = questionPageSlice(page, total, perPage);
  const first = start + 1;
  if (end - start > 1) {
    const last = end;
    return format(
      t({
        comment:
          'Header of a paged list of questions: first and last are the 1-based positions shown, total how many there are.',
      })`Questions ${first}–${last} of ${total}`,
    );
  }
  return format(
    t({
      comment:
        'Header of a paged list of questions showing one: first is its 1-based position, total how many there are.',
    })`Questions ${first} of ${total}`,
  );
}

/**
 * The question an inbox step lands on (TDP-AREQ22: "When Prev or Next lands on
 * a feedback request, the page shows it with its row opened"), among the
 * questions the page shows: the request the item names (its id), else the one
 * with the item's question text, else (async feedback) the first of the item's session; null
 * when the item is not a question of this page.
 */
export function questionForInboxItem(
  item: Pick<InboxItem, 'id' | 'kind' | 'question' | 'session'>,
  questions: readonly Pick<FeedbackResponseItem, 'id' | 'question' | 'sessionId'>[],
): string | null {
  if (item.kind !== 'async_feedback' && item.kind !== 'blocked_question') return null;
  const byId = questions.find(question => question.id === item.id);
  if (byId) return byId.id;
  if (item.question) {
    const byText = questions.find(question => question.question === item.question);
    if (byText) return byText.id;
  }
  // A stopped agent's question that is no request here opens nothing.
  if (item.kind !== 'async_feedback') return null;
  const session = item.session?.id;
  if (session === undefined) return null;
  return questions.find(question => question.sessionId === session)?.id ?? null;
}

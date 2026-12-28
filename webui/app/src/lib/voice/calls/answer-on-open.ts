/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The mark a call's page is opened with when it counts as the Answer: the
 * click on the ring's system notification (specs/WebUI-PRD.md WCALL-AREQ3).
 *
 * It travels in the router's history state, never in the URL. Only this app's
 * own script can set a history entry's state
 * (https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-history-pushstate),
 * so a link from anywhere else (another site, a chat message, an email) opens
 * `/calls/{id}` as a plain page that rings, and never answers a call for the
 * user. It names its call, so it never answers another one. The route clears it
 * once the page has acted on it, so a reload or Back does not answer again.
 */

/** The history state of the page of call `id`, opened to answer it. */
export function answerOnOpenState(id: string): { answerOnOpen: string } {
  return { answerOnOpen: id };
}

/** Whether a history entry's state marks its page as opened to answer call `id`. */
export function opensToAnswer(state: unknown, id: string): boolean {
  return (
    typeof state === 'object' &&
    state !== null &&
    (state as Record<string, unknown>)['answerOnOpen'] === id
  );
}

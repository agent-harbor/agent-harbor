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

import type { FeedbackType } from '@agent-harbor/rest-client';

/** The word a request is shown under: "Notice" for `information`, else "Question". */
export function feedbackRequestKindLabel(type: FeedbackType | string): 'Question' | 'Notice' {
  return type === 'information' ? 'Notice' : 'Question';
}

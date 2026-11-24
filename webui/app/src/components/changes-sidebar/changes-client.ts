/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production `ChangesApi`: the REST client over the browser's auth-aware
 * `fetch` (a 401 sends the viewer to sign-in like every other WebUI call).
 * Which implementation a page gets is decided where its services are built
 * (WTA-AREQ10): the live services build this one, Storybook's setup injects
 * the stand-in (`stand-ins/changes.ts`). Nothing here reads the URL.
 */

import { createAuthAwareFetch } from '../../lib/auth-redirect';
import {
  ChangesApiError,
  createHttpChangesApi,
  emptyReviewRecord,
  type ChangesApi,
  type ReviewRecord,
} from './changes-api';

export function createLiveChangesApi(): ChangesApi {
  // Browser only: the sidebar fetches on mount, never during SSR.
  return createHttpChangesApi(
    typeof window !== 'undefined' ? { fetchImpl: createAuthAwareFetch() } : {},
  );
}

/**
 * A branch session's changes from `GET /api/v1/sessions/{id}/changes`, or, where
 * that answers 404, the task's ungrouped record from
 * `GET /api/v1/tasks/{id}/review-record` (RS-AREQ7) as one group. Where that
 * route is missing too (the server does not have it yet) or fails, the
 * session has no recorded changes: an empty record, so the sidebar shows its
 * categories empty and the page's own Code view, not an error on every poll.
 */
export function withReviewRecordFallback(api: ChangesApi): ChangesApi {
  return {
    ...api,
    sessionChanges: async sessionId => {
      try {
        return await api.sessionChanges(sessionId);
      } catch (error) {
        if (!(error instanceof ChangesApiError) || error.status !== 404) throw error;
        let record: ReviewRecord;
        try {
          record = api.reviewRecord ? await api.reviewRecord(sessionId) : emptyReviewRecord();
        } catch {
          record = emptyReviewRecord();
        }
        return {
          repo: '',
          branch: '',
          sessionId,
          stage: 'working',
          record,
          byMilestone: [],
          byCommit: [],
        };
      }
    },
  };
}

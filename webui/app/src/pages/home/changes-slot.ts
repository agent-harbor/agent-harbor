/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The home page's right column (specs/WebUI-PRD.md, WHOME-AREQ6): ux-changes'
 * changes sidebar (specs/Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ15) in
 * the Manager-conversation scope, its links opening the home page's own
 * conversations and the task pages.
 *
 * In production its data comes from the server only: the AREQ ledger
 * (`GET /api/v1/areqs`), the branch changes (`GET /api/v1/manager/changes`)
 * and the Manager's conversations (where a range comment is sent), through
 * ux-changes' REST client, as the task page's sidebar reads them. A route the
 * server lacks shows as the sidebar's error, never as the in-memory stand-in's
 * AREQs (that stand-in is Storybook's and the tests', injected through the
 * page's services, WTA-AREQ10). Nothing here reads the URL.
 */

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import { createLiveChangesApi } from '../../components/changes-sidebar/changes-client';
import {
  readMilestoneReviews,
  type MilestoneFileReader,
} from '../../components/changes-sidebar/milestone-review';

/** One changes client per browser tab, like the home API; the server builds one per render. */
let sharedApi: ChangesApi | undefined;

/**
 * The home page's production changes service: the REST client, and the
 * milestones the Manager's branches change read through the session file
 * route (the Tests and Implementation Details tabs).
 */
export function createHomeChangesApi(milestones: MilestoneFileReader): ChangesApi {
  if (sharedApi) return sharedApi;
  const api: ChangesApi = {
    ...createLiveChangesApi(),
    milestoneReviews: branches => readMilestoneReviews(branches, milestones),
    // The Specs tab's renderers read their documents through the same route.
    readFile: (sessionId, path) => milestones.read(sessionId, path),
  };
  if (typeof window !== 'undefined') sharedApi = api;
  return api;
}

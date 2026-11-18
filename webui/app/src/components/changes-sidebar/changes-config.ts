/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Changes sidebar choices (Task-Details-Review-Sidebar.md RS-AREQ9..RS-AREQ14).
 *
 * Where the spec leaves an operator question open
 * (`~/ah/manager-ux-questions.md`) the RECOMMENDED option is implemented and
 * kept here, one constant each, so a different answer is a one-line change.
 */

/** Q13: Implementation Details stays a tab between Tests and Code. */
export const KEEP_IMPLEMENTATION_DETAILS_TAB = true;

/** RS-AREQ10: a branch session groups per milestone by default (or per commit). */
export const DEFAULT_BRANCH_GROUPING: BranchGrouping = 'milestone';

/** RS-AREQ9: the Undelivered block is collapsed by default. */
export const UNDELIVERED_COLLAPSED_BY_DEFAULT = true;

/** FM-AREQ44: the Undelivered block groups by stage (or by initiative). */
export const DEFAULT_UNDELIVERED_GROUPING: UndeliveredGrouping = 'stage';

/** Level-triggered (FM-AREQ40): the sidebar re-reads the ledger on this period while visible. */
export const CHANGES_POLL_MS = 5000;

/** RS-AREQ14: the review record's route for one branch session; `{id}` is the session id. */
export const SESSION_CHANGES_PATH = '/api/v1/sessions/{id}/changes';

/**
 * The ledger's REST routes (`/api/v1/areqs`) and the scope routes
 * (`/api/v1/manager/changes`, `/api/v1/sessions/{id}/changes`) are on `agents`, so the
 * sidebar reads real data by default. `?mock=1` in the page URL switches to the in-memory
 * mock (scripted demos, Playwright); `?mock=0` forces the real client.
 */
export const USE_MOCK_CHANGES_API_BY_DEFAULT = false;

/** Which panel the task-details page's right sidebar opens on. */
export const TASK_PAGE_DEFAULT_RIGHT_PANEL: 'files' | 'changes' = 'files';

export type BranchGrouping = 'milestone' | 'commit';
export type UndeliveredGrouping = 'stage' | 'initiative';

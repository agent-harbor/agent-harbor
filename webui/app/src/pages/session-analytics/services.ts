/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Session Analytics page (`/analytics/sessions/<id>`) is given
 * (WTA-AREQ4): the session read (for the project that contains it), the
 * rolled-up analytics read and the prevented-halt leaf names. A story or test
 * supplies a stand-in.
 */

import type { apiClient } from '../../lib/api';

export type SessionAnalyticsApi = Pick<
  typeof apiClient,
  'getSession' | 'getAnalytics' | 'getPreventedHaltLeaves'
>;

export interface SessionAnalyticsPageServices {
  api: SessionAnalyticsApi;
}

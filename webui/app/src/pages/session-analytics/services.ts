/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the Session Analytics page (`/analytics/sessions/<id>`) is given
 * (WTA-AREQ4): the session read (for the project that contains it) and the
 * rolled-up analytics read. A story or test supplies a stand-in.
 */

import type { apiClient } from '../../lib/api';

export type SessionAnalyticsApi = Pick<typeof apiClient, 'getSession' | 'getAnalytics'>;

export interface SessionAnalyticsPageServices {
  api: SessionAnalyticsApi;
}

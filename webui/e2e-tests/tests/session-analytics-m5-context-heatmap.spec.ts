/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Analytics M5 — context heatmap per role (Playwright e2e).
 *
 * e2e_analytics_context_heatmap_per_role: the project view renders a
 * context-size heatmap bucketed by agent role (one row per role, time-bucketed
 * columns) from the rolled-up context-occupancy samples.
 *
 * This E2E is currently parked because the analytics route performs SSR-side
 * route-loader fetches that Playwright `page.route` cannot intercept. The
 * scenario unit suite covers the project heatmap rendering until the mock
 * control API can seed analytics rollups through the same boundary the route
 * consumes.
 */

import { test } from '@playwright/test';

test.describe('Session-Analytics M5 — context heatmap per role', () => {
  test('e2e_analytics_context_heatmap_per_role', async () => {
    test.skip(
      true,
      'Analytics route-loader fetches are SSR-side and cannot be page.route mocked; scenario unit coverage verifies the project heatmap until the mock control API can seed analytics rollups',
    );
  });
});

/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mounts the Health page into the window (M9). See `health-page.tsx`.
 */

import { render } from 'solid-js/web';

import { HealthPage } from './health-page';

const root = document.getElementById('root');
if (root) {
  render(() => <HealthPage />, root);
}

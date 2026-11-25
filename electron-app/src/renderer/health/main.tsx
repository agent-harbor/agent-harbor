/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mounts the Health page into the window (M9). See `health-page.tsx`.
 */

import { render } from 'solid-js/web';

import { startMotion } from '@agent-harbor/webui-shared/lib/motion';

import { followWebuiMotion } from '../ui-motion';
import { HealthPage } from './health-page';

// The page follows the WebUI's `ui.motion` and `ui.motionSpeed`: the root's
// `data-motion` (index.html's motion-off rule) and `--motion-scale`
// (Design-System.md § Motion, "Other surfaces").
startMotion();
void followWebuiMotion(window.agentHarborHealth?.uiMotion?.bind(window.agentHarborHealth));

const root = document.getElementById('root');
if (root) {
  render(() => <HealthPage />, root);
}

/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// @refresh reload
import 'solid-devtools';
import { mount, StartClient } from '@solidjs/start/client';

import { applyWindowControls } from './lib/window-controls';

// The OS window controls' safe area (the Electron app on macOS), before the
// first paint so the top bars never lay out under the traffic lights.
applyWindowControls();

// SolidStart's mount hydrates the server-rendered application. Electron swaps
// this file for entry-client-csr.tsx during its static client build.
export default mount(() => <StartClient />, document.getElementById('app')!);

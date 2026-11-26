// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A shared-tier plugin: the host refuses its intents (README.md).
import { runProbe } from '../probe.mjs';

export function activate(ctx) {
  runProbe(ctx, { panel: 'panel', scope: 'shared' });
}

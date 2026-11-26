// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A tenant-tier plugin that runs intents on request (README.md).
import { runProbe } from '../probe.mjs';

export function activate(ctx) {
  runProbe(ctx, { panel: 'panel' });
}

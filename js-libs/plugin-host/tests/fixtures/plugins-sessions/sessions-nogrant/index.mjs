// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// `data.read` only, which does not imply `sessions.read`: refused (README.md).
import { runProbe } from '../probe.mjs';

export async function activate(ctx) {
  await runProbe(ctx, { panel: 'panel', initialStatus: 'running' });
}

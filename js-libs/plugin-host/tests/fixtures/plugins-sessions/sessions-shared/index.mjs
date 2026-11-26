// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Granted, but its only panel runs in the shared tier, which has no tenant:
// refused (README.md).
import { runProbe } from '../probe.mjs';

export async function activate(ctx) {
  await runProbe(ctx, { panel: 'panel', scope: 'shared', initialStatus: 'running' });
}

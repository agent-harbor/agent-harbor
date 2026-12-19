// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// See ../README.md.
import { runProbe } from '../probe.mjs';

export async function activate(ctx) {
  await runProbe(ctx, { scope: 'shared' });
}

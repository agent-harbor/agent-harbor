// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Declares sessions.read, data.read and network egress, none of which implies
// repositories.read: refused (README.md).
import { runProbe } from '../probe.mjs';

export async function activate(ctx) {
  await runProbe(ctx, { panel: 'panel' });
}
